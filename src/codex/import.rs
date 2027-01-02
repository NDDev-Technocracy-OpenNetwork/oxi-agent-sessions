use super::{
    MAX_FILE_BYTES, MAX_LINE_BYTES, MAX_LINES, Object, Part, RolloutProfile, SkippedRowCounts,
    UnifiedError, UnifiedRules, UnifiedStats, parse_unified_rollout, sha256_hex, timestamp, uuid,
};
use crate::replay::identifier;
use crate::{Error, Event, Kind, MAX_INPUT, MAX_LINE, MAX_TEXT, Record, Snapshot, digest};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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

/// Closed outcome classification for rollout import and structural binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportOutcome {
    Ok,
    InvalidOptions,
    InvalidInput,
    Limit,
}

impl From<ImportError> for ImportOutcome {
    fn from(error: ImportError) -> Self {
        match error {
            ImportError::InvalidOptions => Self::InvalidOptions,
            ImportError::InvalidInput => Self::InvalidInput,
            ImportError::Limit => Self::Limit,
        }
    }
}

/// Closed numeric and enum counters for one rollout import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportTelemetry {
    pub schema: u8,
    pub profile: RolloutProfile,
    pub total_lines: usize,
    pub file_bytes: usize,
    pub messages_emitted: usize,
    pub rows_skipped_non_message: usize,
    pub rows_skipped_by_kind: SkippedRowCounts,
    pub outcome: ImportOutcome,
}

/// Closed numeric and enum counters for one structural binding run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindTelemetry {
    pub schema: u8,
    pub profile: RolloutProfile,
    pub total_lines: usize,
    pub file_bytes: usize,
    pub messages_emitted: usize,
    pub rows_skipped_non_message: usize,
    pub rows_skipped_by_kind: SkippedRowCounts,
    pub structural_links_applied: usize,
    pub outcome: ImportOutcome,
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

/// Explicit structural classification and intra-rollout links for one imported line.
///
/// Carries no witness, actor or delivery fields; linked records remain unwitnessed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StructuralLink {
    pub line: usize,
    pub content_sha256: String,
    pub kind: Kind,
    pub reply_to_line: Option<usize>,
    pub cites_lines: Vec<usize>,
    pub corrects_line: Option<usize>,
    pub supersedes_line: Option<usize>,
}

impl<'de> Deserialize<'de> for StructuralLink {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            line: usize,
            content_sha256: String,
            #[serde(deserialize_with = "crate::wire::label")]
            kind: Kind,
            #[serde(default)]
            reply_to_line: Option<usize>,
            #[serde(default)]
            cites_lines: Vec<usize>,
            #[serde(default)]
            corrects_line: Option<usize>,
            #[serde(default)]
            supersedes_line: Option<usize>,
        }

        let Object(fields) = Object::<Fields>::deserialize(input)?;
        Ok(Self {
            line: fields.line,
            content_sha256: fields.content_sha256,
            kind: fields.kind,
            reply_to_line: fields.reply_to_line,
            cites_lines: fields.cites_lines,
            corrects_line: fields.corrects_line,
            supersedes_line: fields.supersedes_line,
        })
    }
}

/// Import a complete, LF-terminated rollout as notes without witnesses or links
/// using the strict profile.
/// Source timestamps are retained in locations. Both event clocks use the caller's tick.
pub fn import_rollout(bytes: &[u8], options: &ImportOptions) -> Result<Imported, ImportError> {
    import_rollout_with_profile(bytes, options, RolloutProfile::Strict)
}

/// Import a complete, LF-terminated rollout as notes without witnesses or links
/// using the selected rollout profile.
/// Source timestamps are retained in locations. Both event clocks use the caller's tick.
pub fn import_rollout_with_profile(
    bytes: &[u8],
    options: &ImportOptions,
    profile: RolloutProfile,
) -> Result<Imported, ImportError> {
    import_rollout_with_telemetry(bytes, options, profile).0
}

/// Import a complete, LF-terminated rollout using the selected rollout profile
/// and return closed operational telemetry.
pub fn import_rollout_with_telemetry(
    bytes: &[u8],
    options: &ImportOptions,
    profile: RolloutProfile,
) -> (Result<Imported, ImportError>, ImportTelemetry) {
    let mut stats = UnifiedStats::default();
    let result = match profile {
        RolloutProfile::Strict => import_rollout_strict(bytes, options, &mut stats.scanned_lines),
        RolloutProfile::Unified => import_rollout_unified(bytes, options, &mut stats),
    };
    let (messages_emitted, outcome) = match &result {
        Ok(imported) => (imported.records.len(), ImportOutcome::Ok),
        Err(error) => (0, ImportOutcome::from(*error)),
    };
    let telemetry = ImportTelemetry {
        schema: 1,
        profile,
        total_lines: stats.scanned_lines,
        file_bytes: bytes.len(),
        messages_emitted,
        rows_skipped_non_message: stats.skipped.total(),
        rows_skipped_by_kind: stats.skipped,
        outcome,
    };
    (result, telemetry)
}

fn import_rollout_strict(
    bytes: &[u8],
    options: &ImportOptions,
    total_lines: &mut usize,
) -> Result<Imported, ImportError> {
    options.validate()?;
    let file = file_text(bytes)?;
    let mut lines = file.split_inclusive('\n').enumerate();
    let (_, header) = lines.next().ok_or(ImportError::InvalidInput)?;
    *total_lines += 1;
    let thread = thread_id(header)?;
    let origin = &options.origin;
    let revision = options.revision;
    let source = format!("codex:{origin}:{thread}");
    let file_sha256 = digest(bytes);
    let mut records = Vec::new();
    let mut locations = Vec::new();
    let mut start = header.len();
    for (index, raw) in lines {
        *total_lines += 1;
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

fn import_rollout_unified(
    bytes: &[u8],
    options: &ImportOptions,
    stats: &mut UnifiedStats,
) -> Result<Imported, ImportError> {
    options.validate()?;
    let rollout = parse_unified_rollout(
        bytes,
        UnifiedRules {
            max_id_len: 94,
            max_text_bytes: Some(MAX_TEXT),
            reject_blank_text: true,
        },
        stats,
    )
    .map_err(|err| match err {
        UnifiedError::Limit => ImportError::Limit,
        UnifiedError::Malformed => ImportError::InvalidInput,
    })?;
    let origin = &options.origin;
    let revision = options.revision;
    let source = format!("codex:{origin}:{}", rollout.session_id);
    let file_sha256 = digest(bytes);
    let mut records = Vec::with_capacity(rollout.messages.len());
    let mut locations = Vec::with_capacity(rollout.messages.len());
    for message in rollout.messages {
        let line = message.line;
        let native = match &message.id {
            Some(id) => format!("m:{id}"),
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
                text: message.text,
                reply_to: None,
                cites: Vec::new(),
                corrects: None,
                supersedes: None,
                mirror_of: None,
            }),
        });
        let end = message.line_start + message.line_raw.len();
        locations.push(Location {
            line,
            raw: [message.line_start, end - 1],
            timestamp: message.timestamp,
            message_id: message.id,
        });
    }
    check_output(&records)?;
    Ok(Imported {
        records,
        file_sha256,
        locations,
    })
}

/// Apply caller-supplied structural links to an imported rollout without adding witnesses.
///
/// Verifies the complete file digest, per-line decoded content digests and intra-file
/// targets atomically before returning only `Record::Event` values.
pub fn compose_structural_records(
    imported: &Imported,
    expected_file_sha256: &str,
    links: &[StructuralLink],
) -> Result<Vec<Record>, ImportError> {
    if !sha256_hex(expected_file_sha256)
        || expected_file_sha256 != imported.file_sha256
        || imported.records.is_empty()
        || imported.records.len() != imported.locations.len()
    {
        return Err(ImportError::InvalidInput);
    }

    let mut by_line = BTreeMap::new();
    for (idx, (record, location)) in imported.records.iter().zip(&imported.locations).enumerate() {
        let Record::Event { event } = record else {
            return Err(ImportError::InvalidInput);
        };
        let content_hash = digest(event.text.as_bytes());
        if by_line
            .insert(location.line, (idx, event.id.clone(), content_hash))
            .is_some()
        {
            return Err(ImportError::InvalidInput);
        }
    }

    let mut records = imported.records.clone();
    let mut seen_lines = BTreeSet::new();
    for link in links {
        if !seen_lines.insert(link.line)
            || !sha256_hex(&link.content_sha256)
            || link.cites_lines.len() > 16
        {
            return Err(ImportError::InvalidInput);
        }
        let Some(&(record_idx, _, ref actual_hash)) = by_line.get(&link.line) else {
            return Err(ImportError::InvalidInput);
        };
        if link.content_sha256 != *actual_hash {
            return Err(ImportError::InvalidInput);
        }

        let resolve = |target_line: usize| -> Result<String, ImportError> {
            if target_line == link.line {
                return Err(ImportError::InvalidInput);
            }
            by_line
                .get(&target_line)
                .map(|(_, id, _)| id.clone())
                .ok_or(ImportError::InvalidInput)
        };

        let reply_to = link.reply_to_line.map(resolve).transpose()?;
        let mut seen_cites = BTreeSet::new();
        let mut cites = Vec::with_capacity(link.cites_lines.len());
        for &target_line in &link.cites_lines {
            if !seen_cites.insert(target_line) {
                return Err(ImportError::InvalidInput);
            }
            cites.push(resolve(target_line)?);
        }
        let corrects = link.corrects_line.map(resolve).transpose()?;
        let supersedes = link.supersedes_line.map(resolve).transpose()?;

        let Record::Event { event } = &mut records[record_idx] else {
            return Err(ImportError::InvalidInput);
        };
        event.kind = link.kind;
        event.reply_to = reply_to;
        event.cites = cites;
        event.corrects = corrects;
        event.supersedes = supersedes;
    }

    check_output(&records)?;
    Ok(records)
}

/// Apply caller-supplied structural links to an imported rollout without adding witnesses
/// and return closed operational telemetry.
pub fn compose_structural_records_with_telemetry(
    imported: &Imported,
    expected_file_sha256: &str,
    links: &[StructuralLink],
    import_telemetry: ImportTelemetry,
) -> (Result<Vec<Record>, ImportError>, BindTelemetry) {
    let invalid = || {
        (
            Err(ImportError::InvalidInput),
            BindTelemetry {
                schema: 1,
                profile: import_telemetry.profile,
                total_lines: 0,
                file_bytes: 0,
                messages_emitted: 0,
                rows_skipped_non_message: 0,
                rows_skipped_by_kind: SkippedRowCounts::default(),
                structural_links_applied: 0,
                outcome: ImportOutcome::InvalidInput,
            },
        )
    };
    let Some(skipped_total) = import_telemetry.rows_skipped_by_kind.checked_total() else {
        return invalid();
    };
    if import_telemetry.schema != 1
        || import_telemetry.outcome != ImportOutcome::Ok
        || import_telemetry.messages_emitted != imported.records.len()
        || skipped_total != import_telemetry.rows_skipped_non_message
        || (import_telemetry.profile != RolloutProfile::Unified && skipped_total != 0)
        || Some(import_telemetry.total_lines)
            != 1usize
                .checked_add(import_telemetry.messages_emitted)
                .and_then(|n| n.checked_add(skipped_total))
        || import_telemetry.total_lines > MAX_LINES
        || !(1..=MAX_FILE_BYTES).contains(&import_telemetry.file_bytes)
    {
        return invalid();
    }

    let result = compose_structural_records(imported, expected_file_sha256, links);
    let (messages_emitted, structural_links_applied, outcome) = match &result {
        Ok(records) => (records.len(), links.len(), ImportOutcome::Ok),
        Err(error) => (0, 0, ImportOutcome::from(*error)),
    };
    let telemetry = BindTelemetry {
        schema: 1,
        profile: import_telemetry.profile,
        total_lines: import_telemetry.total_lines,
        file_bytes: import_telemetry.file_bytes,
        messages_emitted,
        rows_skipped_non_message: skipped_total,
        rows_skipped_by_kind: import_telemetry.rows_skipped_by_kind,
        structural_links_applied,
        outcome,
    };
    (result, telemetry)
}
