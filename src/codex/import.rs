use super::{MAX_FILE_BYTES, MAX_LINE_BYTES, MAX_LINES, Object, Part, timestamp, uuid};
use crate::replay::identifier;
use crate::{Error, Event, Kind, MAX_INPUT, MAX_LINE, MAX_TEXT, Record, Snapshot, digest};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};

/// Caller-supplied identity, scope and observation time for one rollout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOptions {
    pub origin: String,
    pub revision: u32,
    pub project: String,
    pub scope: String,
    pub tick: u64,
}

/// Notes in file order and their corresponding source locations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    pub records: Vec<Record>,
    /// Lowercase SHA-256 of the original bytes, including the final LF.
    pub file_sha256: String,
    pub locations: Vec<Location>,
}

/// One message in the original file. The header occupies line one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub line: usize,
    /// Half-open byte range from the start of the line up to its LF.
    pub raw: [usize; 2],
    pub timestamp: String,
    pub message_id: Option<String>,
}

/// Import failures carry no source data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportError {
    InvalidOptions,
    InvalidInput,
    Limit,
}

impl ImportOptions {
    fn validate(&self) -> Result<(), ImportError> {
        if !(1..=12).contains(&self.origin.len())
            || !self
                .origin
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || self.revision == 0
            || !identifier(&self.project)
            || !identifier(&self.scope)
        {
            return Err(ImportError::InvalidOptions);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row<P> {
    timestamp: String,
    ordinal: u64,
    #[serde(rename = "type")]
    kind: String,
    payload: Object<P>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    id: String,
    session_id: String,
    timestamp: String,
    cwd: String,
    originator: String,
    cli_version: String,
    model_provider: String,
    source: String,
    history_mode: String,
    base_instructions: Object<Instructions>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Instructions {
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, deserialize_with = "present_id")]
    id: Option<String>,
    role: String,
    content: [Object<Part>; 1],
}

// Only an omitted key gets the default. A present value must be a string.
fn present_id<'de, D: Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

fn file_text(bytes: &[u8]) -> Result<&str, ImportError> {
    if bytes.len() > MAX_FILE_BYTES
        || bytes
            .split_inclusive(|&b| b == b'\n')
            .enumerate()
            .any(|(index, line)| index >= MAX_LINES || line.len() > MAX_LINE_BYTES)
    {
        return Err(ImportError::Limit);
    }
    let file = std::str::from_utf8(bytes).map_err(|_| ImportError::InvalidInput)?;
    if !file.ends_with('\n') || file.contains('\r') {
        return Err(ImportError::InvalidInput);
    }
    Ok(file)
}

fn milliseconds(value: &str) -> bool {
    value.len() == 24 && timestamp(value)
}

fn row<P: DeserializeOwned>(
    line: &str,
    index: usize,
    kind: &str,
) -> Result<(String, P), ImportError> {
    let Object(row): Object<Row<P>> =
        serde_json::from_str(line).map_err(|_| ImportError::InvalidInput)?;
    if row.ordinal != index as u64 || row.kind != kind || !milliseconds(&row.timestamp) {
        return Err(ImportError::InvalidInput);
    }
    Ok((row.timestamp, row.payload.0))
}

fn thread_id(line: &str) -> Result<String, ImportError> {
    let (_, header) = row::<Header>(line, 0, "session_meta")?;
    if !uuid(&header.id)
        || header.id.bytes().any(|b| b.is_ascii_uppercase())
        || header.id != header.session_id
        || !milliseconds(&header.timestamp)
        || !header.cwd.starts_with('/')
        || header.originator.trim().is_empty()
        || header.cli_version.trim().is_empty()
        || header.model_provider.trim().is_empty()
        || header.source != "cli"
        || header.history_mode != "paginated"
        || !header.base_instructions.0.text.is_empty()
    {
        return Err(ImportError::InvalidInput);
    }
    Ok(header.id)
}

fn check_output(records: &[Record]) -> Result<(), ImportError> {
    if records.is_empty() {
        return Err(ImportError::InvalidInput);
    }
    let mut line = Vec::new();
    let mut total = 0;
    for record in records {
        line.clear();
        serde_json::to_writer(&mut line, record).map_err(|_| ImportError::InvalidInput)?;
        line.push(b'\n');
        total += line.len();
        if line.len() > MAX_LINE || total > MAX_INPUT {
            return Err(ImportError::Limit);
        }
    }
    // Every line has a distinct event ID. A repeated provider ID therefore
    // collides on (source, native, revision) during ordinary snapshot replay.
    Snapshot::default()
        .apply(records)
        .map_err(|error| match error {
            Error::Limit => ImportError::Limit,
            _ => ImportError::InvalidInput,
        })
}

/// Import a complete, LF-terminated rollout as notes without witnesses or links.
/// Source timestamps are retained in locations. Both event clocks use the caller's tick.
pub fn import_rollout(bytes: &[u8], options: &ImportOptions) -> Result<Imported, ImportError> {
    options.validate()?;
    let file = file_text(bytes)?;
    let mut lines = file.split_inclusive('\n').enumerate();
    let (_, header) = lines.next().ok_or(ImportError::InvalidInput)?;
    let thread = thread_id(header)?;
    let origin = &options.origin;
    let revision = options.revision;
    let source = format!("codex:{origin}:{thread}");
    let file_sha256 = digest(bytes);
    let mut records = Vec::new();
    let mut locations = Vec::new();
    let mut start = header.len();
    for (index, raw) in lines {
        let line = index + 1;
        let (timestamp, message) = row::<Message>(raw, index, "response_item")?;
        let [Object(part)] = message.content;
        if part.text.len() > MAX_TEXT {
            return Err(ImportError::Limit);
        }
        if message.kind != "message"
            || part.text.trim().is_empty()
            || !matches!(
                (message.role.as_str(), part.kind.as_str()),
                ("user", "input_text") | ("assistant", "output_text")
            )
        {
            return Err(ImportError::InvalidInput);
        }
        let native = match &message.id {
            Some(id) if id.len() <= 94 && identifier(id) => format!("m:{id}"),
            Some(_) => return Err(ImportError::InvalidInput),
            None => format!("l:{revision}:{line}"),
        };
        records.push(Record::Event {
            event: Box::new(Event {
                id: format!("c:{origin}:{revision}:{file_sha256}:{line}"),
                source: source.clone(),
                native,
                revision,
                project: options.project.clone(),
                scope: options.scope.clone(),
                kind: Kind::Note,
                role: message.role,
                effective: options.tick,
                seen: options.tick,
                text: part.text,
                reply_to: None,
                cites: Vec::new(),
                corrects: None,
                supersedes: None,
                mirror_of: None,
            }),
        });
        let end = start + raw.len();
        locations.push(Location {
            line,
            raw: [start, end - 1],
            timestamp,
            message_id: message.id,
        });
        start = end;
    }
    check_output(&records)?;
    Ok(Imported {
        records,
        file_sha256,
        locations,
    })
}
