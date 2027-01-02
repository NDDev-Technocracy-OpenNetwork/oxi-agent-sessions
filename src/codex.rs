//! Import a fictional Codex rollout or check a literal span in a supplied file.
//!
//! Byte equality depends on an independently trusted binding. It establishes
//! neither identity nor authorization, access, freshness or decision authority.

use crate::digest;
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;

mod import;
pub use import::{
    BindTelemetry, ImportError, ImportOptions, ImportOutcome, ImportTelemetry, Imported, Location,
    StructuralLink, compose_structural_records, compose_structural_records_with_telemetry,
    import_rollout, import_rollout_with_profile, import_rollout_with_telemetry,
};

/// Rollout format profile for Codex import and byte verification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RolloutProfile {
    #[default]
    Strict,
    Unified,
}

/// Counts of valid non-message rows skipped by the unified rollout parser.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkippedRowCounts {
    pub turn_context: usize,
    pub event_msg: usize,
    pub function_call: usize,
    pub function_call_output: usize,
    pub reasoning: usize,
    pub developer_message: usize,
}

impl SkippedRowCounts {
    /// Return the sum of all skipped row kinds, or `None` on `usize` overflow.
    pub fn checked_total(self) -> Option<usize> {
        self.turn_context
            .checked_add(self.event_msg)?
            .checked_add(self.function_call)?
            .checked_add(self.function_call_output)?
            .checked_add(self.reasoning)?
            .checked_add(self.developer_message)
    }

    pub(crate) fn total(self) -> usize {
        self.checked_total()
            .expect("parsed rollout skipped rows fit within MAX_LINES")
    }
}

/// Closed outcome classification for byte verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyOutcome {
    BytesMatch,
    Missing,
    Ambiguous,
    InvalidBinding,
    Limit,
    Malformed,
    Mismatch,
    NotLiteral,
}

impl From<Gap> for VerifyOutcome {
    fn from(gap: Gap) -> Self {
        match gap {
            Gap::Missing => Self::Missing,
            Gap::Ambiguous => Self::Ambiguous,
            Gap::InvalidBinding => Self::InvalidBinding,
            Gap::Limit => Self::Limit,
            Gap::Malformed => Self::Malformed,
            Gap::Mismatch => Self::Mismatch,
            Gap::NotLiteral => Self::NotLiteral,
        }
    }
}

/// Closed numeric and enum counters for one byte verification check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyTelemetry {
    pub schema: u8,
    pub profile: RolloutProfile,
    pub candidate_count: usize,
    pub scanned_lines: usize,
    pub file_bytes: usize,
    pub rows_skipped_non_message: usize,
    pub rows_skipped_by_kind: SkippedRowCounts,
    pub outcome: VerifyOutcome,
}

/// Maximum size of one source file, including every line feed.
pub const MAX_FILE_BYTES: usize = 1_048_576;
const MAX_LINES: usize = 2048;
const MAX_LINE_BYTES: usize = 65_536;

/// External reference for one occurrence in one revision.
///
/// The three SHA-256 values cover the complete raw file, the complete decoded
/// text and the selected decoded bytes, respectively. The line is one-based.
#[derive(Clone)]
pub struct Binding {
    pub origin: String,
    pub session: String,
    pub message: String,
    pub role: String,
    pub revision: u64,
    pub line: usize,
    /// Inclusive UTF-8 byte offset in the decoded text.
    pub start: usize,
    /// Exclusive UTF-8 byte offset in the decoded text.
    pub end: usize,
    pub file_sha256: String,
    pub content_sha256: String,
    pub span_sha256: String,
}

/// One source supplied in memory. Byte zero is the start of the JSONL file.
pub struct Candidate<'a> {
    pub origin: &'a str,
    pub revision: u64,
    pub bytes: &'a [u8],
}

/// A one-based line and half-open byte ranges in the decoded text and raw file.
#[derive(Debug, Eq, PartialEq)]
pub struct Offsets {
    pub line: usize,
    pub decoded: [usize; 2],
    pub raw: [usize; 2],
}

/// A reason the check could not establish equality. Contains no input data.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Gap {
    Missing,
    Ambiguous,
    InvalidBinding,
    Limit,
    Malformed,
    Mismatch,
    NotLiteral,
}

impl Binding {
    /// Check the reference fields independently of any candidate.
    pub fn validate(&self) -> Result<(), Gap> {
        if !identifier(&self.origin)
            || !identifier(&self.message)
            || !uuid(&self.session)
            || !matches!(self.role.as_str(), "user" | "assistant")
            || self.revision == 0
            || self.line < 2
            || self.start >= self.end
            || !sha256_hex(&self.file_sha256)
            || !sha256_hex(&self.content_sha256)
            || !sha256_hex(&self.span_sha256)
        {
            return Err(Gap::InvalidBinding);
        }
        Ok(())
    }
}

fn identifier(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}

fn uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn lowercase_uuid(value: &str) -> bool {
    uuid(value) && !value.bytes().any(|b| b.is_ascii_uppercase())
}

fn sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

enum StrictJson {
    Null,
    Bool,
    Uint(u64),
    OtherNumber,
    String(String),
    Array(Vec<StrictJson>),
    Object(BTreeMap<String, StrictJson>),
}

impl<'de> Deserialize<'de> for StrictJson {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct StrictVisitor;

        impl<'de> Visitor<'de> for StrictVisitor {
            type Value = StrictJson;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON value without duplicate object keys")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<StrictJson, E> {
                Ok(StrictJson::Null)
            }

            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<StrictJson, E> {
                Ok(StrictJson::Bool)
            }

            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<StrictJson, E> {
                Ok(StrictJson::OtherNumber)
            }

            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<StrictJson, E> {
                Ok(StrictJson::Uint(value))
            }

            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<StrictJson, E> {
                Ok(StrictJson::OtherNumber)
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<StrictJson, E> {
                Ok(StrictJson::String(value.to_owned()))
            }

            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<StrictJson, E> {
                Ok(StrictJson::String(value))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<StrictJson, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element::<StrictJson>()? {
                    items.push(item);
                }
                Ok(StrictJson::Array(items))
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<StrictJson, M::Error> {
                let mut entries = BTreeMap::new();
                while let Some((key, value)) = map.next_entry::<String, StrictJson>()? {
                    if entries.insert(key, value).is_some() {
                        return Err(serde::de::Error::custom("duplicate key"));
                    }
                }
                Ok(StrictJson::Object(entries))
            }
        }

        input.deserialize_any(StrictVisitor)
    }
}

enum UnifiedError {
    Limit,
    Malformed,
}

struct UnifiedRules {
    max_id_len: usize,
    max_text_bytes: Option<usize>,
    reject_blank_text: bool,
}

struct UnifiedMessage<'a> {
    line: usize,
    line_start: usize,
    line_raw: &'a str,
    timestamp: String,
    id: Option<String>,
    role: String,
    parts: Vec<String>,
    text: String,
}

struct UnifiedRollout<'a> {
    session_id: String,
    messages: Vec<UnifiedMessage<'a>>,
}

fn take_string(map: &mut BTreeMap<String, StrictJson>, key: &str) -> Result<String, UnifiedError> {
    match map.remove(key) {
        Some(StrictJson::String(value)) => Ok(value),
        _ => Err(UnifiedError::Malformed),
    }
}

fn take_object(
    map: &mut BTreeMap<String, StrictJson>,
    key: &str,
) -> Result<BTreeMap<String, StrictJson>, UnifiedError> {
    match map.remove(key) {
        Some(StrictJson::Object(value)) => Ok(value),
        _ => Err(UnifiedError::Malformed),
    }
}

#[derive(Default)]
struct UnifiedStats {
    scanned_lines: usize,
    skipped: SkippedRowCounts,
}

fn parse_unified_rollout<'a>(
    bytes: &'a [u8],
    rules: UnifiedRules,
    stats: &mut UnifiedStats,
) -> Result<UnifiedRollout<'a>, UnifiedError> {
    if bytes.len() > MAX_FILE_BYTES
        || bytes
            .split_inclusive(|&b| b == b'\n')
            .enumerate()
            .any(|(index, line)| index >= MAX_LINES || line.len() > MAX_LINE_BYTES)
    {
        return Err(UnifiedError::Limit);
    }
    let file = std::str::from_utf8(bytes).map_err(|_| UnifiedError::Malformed)?;
    if !file.ends_with('\n') || file.contains('\r') {
        return Err(UnifiedError::Malformed);
    }

    let mut session_id = None;
    let mut has_ordinal = false;
    let mut seen_ids = BTreeSet::new();
    let mut messages = Vec::new();
    let mut line_start = 0;

    for (index, raw_line) in file.split_inclusive('\n').enumerate() {
        stats.scanned_lines += 1;
        let StrictJson::Object(mut row) =
            serde_json::from_str::<StrictJson>(raw_line).map_err(|_| UnifiedError::Malformed)?
        else {
            return Err(UnifiedError::Malformed);
        };
        let row_ts = take_string(&mut row, "timestamp")?;
        if !timestamp(&row_ts) {
            return Err(UnifiedError::Malformed);
        }
        let row_type = take_string(&mut row, "type")?;
        let mut payload = take_object(&mut row, "payload")?;

        if index == 0 {
            if let Some(ordinal) = row.remove("ordinal") {
                if !matches!(ordinal, StrictJson::Uint(0)) {
                    return Err(UnifiedError::Malformed);
                }
                has_ordinal = true;
            }
            if !row.is_empty() || row_type != "session_meta" {
                return Err(UnifiedError::Malformed);
            }
            let id = take_string(&mut payload, "id")?;
            let sid = take_string(&mut payload, "session_id")?;
            let cwd = take_string(&mut payload, "cwd")?;
            if !lowercase_uuid(&id) || id != sid || !cwd.starts_with('/') {
                return Err(UnifiedError::Malformed);
            }
            if let Some(payload_ts) = payload.get("timestamp") {
                match payload_ts {
                    StrictJson::String(ts) if timestamp(ts) => {}
                    _ => return Err(UnifiedError::Malformed),
                }
            }
            session_id = Some(id);
        } else {
            if has_ordinal
                && !matches!(row.remove("ordinal"), Some(StrictJson::Uint(n)) if n == index as u64)
            {
                return Err(UnifiedError::Malformed);
            }
            if !row.is_empty() {
                return Err(UnifiedError::Malformed);
            }
            match row_type.as_str() {
                "turn_context" => stats.skipped.turn_context += 1,
                "event_msg" => stats.skipped.event_msg += 1,
                "response_item" => {
                    let payload_type = take_string(&mut payload, "type")?;
                    match payload_type.as_str() {
                        "function_call" => stats.skipped.function_call += 1,
                        "function_call_output" => stats.skipped.function_call_output += 1,
                        "reasoning" => stats.skipped.reasoning += 1,
                        "message" => {
                            let role = take_string(&mut payload, "role")?;
                            match role.as_str() {
                                "developer" => stats.skipped.developer_message += 1,
                                "user" | "assistant" => {
                                    let id = match payload.remove("id") {
                                        None => None,
                                        Some(StrictJson::String(id))
                                            if id.len() <= rules.max_id_len && identifier(&id) =>
                                        {
                                            if !seen_ids.insert(id.clone()) {
                                                return Err(UnifiedError::Malformed);
                                            }
                                            Some(id)
                                        }
                                        Some(_) => return Err(UnifiedError::Malformed),
                                    };
                                    let Some(StrictJson::Array(raw_parts)) =
                                        payload.remove("content")
                                    else {
                                        return Err(UnifiedError::Malformed);
                                    };
                                    if raw_parts.is_empty() || !payload.is_empty() {
                                        return Err(UnifiedError::Malformed);
                                    }
                                    let expected_part = if role == "user" {
                                        "input_text"
                                    } else {
                                        "output_text"
                                    };
                                    let mut parts = Vec::with_capacity(raw_parts.len());
                                    for item in raw_parts {
                                        let StrictJson::Object(mut part) = item else {
                                            return Err(UnifiedError::Malformed);
                                        };
                                        let part_type = take_string(&mut part, "type")?;
                                        let part_text = take_string(&mut part, "text")?;
                                        if part_type != expected_part || !part.is_empty() {
                                            return Err(UnifiedError::Malformed);
                                        }
                                        parts.push(part_text);
                                    }
                                    let text = if parts.len() == 1 {
                                        parts[0].clone()
                                    } else {
                                        parts.join("\n")
                                    };
                                    if rules.max_text_bytes.is_some_and(|max| text.len() > max) {
                                        return Err(UnifiedError::Limit);
                                    }
                                    let empty = if rules.reject_blank_text {
                                        text.trim().is_empty()
                                    } else {
                                        text.is_empty()
                                    };
                                    if empty {
                                        return Err(UnifiedError::Malformed);
                                    }
                                    messages.push(UnifiedMessage {
                                        line: index + 1,
                                        line_start,
                                        line_raw: raw_line,
                                        timestamp: row_ts,
                                        id,
                                        role,
                                        parts,
                                        text,
                                    });
                                }
                                _ => return Err(UnifiedError::Malformed),
                            }
                        }
                        _ => return Err(UnifiedError::Malformed),
                    }
                }
                _ => return Err(UnifiedError::Malformed),
            }
        }
        line_start += raw_line.len();
    }

    let session_id = session_id.ok_or(UnifiedError::Malformed)?;
    Ok(UnifiedRollout {
        session_id,
        messages,
    })
}

// A derived struct can also deserialize from a sequence. Enter through a map
// visitor at each object boundary, preserving duplicate keys for the derive.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct Named<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for Named<T> {
            type Value = T;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map))
            }
        }

        input.deserialize_map(Named(PhantomData)).map(Self)
    }
}

impl<'de> Deserialize<'de> for Binding {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            origin: String,
            session: String,
            message: String,
            role: String,
            revision: u64,
            line: usize,
            start: usize,
            end: usize,
            file_sha256: String,
            content_sha256: String,
            span_sha256: String,
        }

        let Object(fields) = Object::<Fields>::deserialize(input)?;
        Ok(Self {
            origin: fields.origin,
            session: fields.session,
            message: fields.message,
            role: fields.role,
            revision: fields.revision,
            line: fields.line,
            start: fields.start,
            end: fields.end,
            file_sha256: fields.file_sha256,
            content_sha256: fields.content_sha256,
            span_sha256: fields.span_sha256,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record<P> {
    timestamp: String,
    #[serde(rename = "type")]
    kind: String,
    payload: Object<P>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    id: String,
    session_id: String,
    cwd: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    role: String,
    content: [Object<Part>; 1],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    #[serde(rename = "type")]
    kind: String,
    text: String,
}

fn timestamp(value: &str) -> bool {
    let pattern: &[u8] = match value.len() {
        20 => b"####-##-##T##:##:##Z",
        24 => b"####-##-##T##:##:##.###Z",
        _ => return false,
    };
    if !value.bytes().zip(pattern).all(|(b, &p)| match p {
        b'#' => b.is_ascii_digit(),
        _ => b == p,
    }) {
        return false;
    }

    let number = |range: std::ops::Range<usize>| {
        value.as_bytes()[range]
            .iter()
            .fold(0u32, |n, &b| 10 * n + u32::from(b - b'0'))
    };
    let year = number(0..4);
    if year == 0 {
        return false;
    }
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match number(5..7) {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&number(8..10))
        && number(11..13) < 24
        && number(14..16) < 60
        && number(17..19) < 60
}

fn payload<P: DeserializeOwned>(line: &str, expected: &str) -> Result<P, Gap> {
    let Object(record): Object<Record<P>> =
        serde_json::from_str(line).map_err(|_| Gap::Malformed)?;
    if record.kind != expected || !timestamp(&record.timestamp) {
        return Err(Gap::Malformed);
    }
    Ok(record.payload.0)
}

struct Target<'a> {
    line_start: usize,
    line: &'a str,
    parts: Vec<String>,
    text: String,
}

fn find_target_strict<'a>(
    binding: &Binding,
    bytes: &'a [u8],
    scanned_lines: &mut usize,
) -> Result<Target<'a>, Gap> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(Gap::Limit);
    }
    let file = std::str::from_utf8(bytes).map_err(|_| Gap::Malformed)?;
    if !file.ends_with('\n') || file.contains('\r') {
        return Err(Gap::Malformed);
    }

    let mut ids = BTreeSet::new();
    let mut target = None;
    let mut line_start = 0;
    let mut same_session = false;
    for (index, line) in file.split_inclusive('\n').enumerate() {
        if index >= MAX_LINES || line.len() > MAX_LINE_BYTES {
            return Err(Gap::Limit);
        }
        *scanned_lines += 1;
        if index == 0 {
            let meta: Metadata = payload(line, "session_meta")?;
            if !uuid(&meta.id) || meta.id != meta.session_id || !meta.cwd.starts_with('/') {
                return Err(Gap::Malformed);
            }
            same_session = meta.id == binding.session;
        } else {
            let message: Message = payload(line, "response_item")?;
            let [Object(part)] = message.content;
            if message.kind != "message"
                || !identifier(&message.id)
                || part.text.is_empty()
                || !matches!(
                    (message.role.as_str(), part.kind.as_str()),
                    ("user", "input_text") | ("assistant", "output_text")
                )
            {
                return Err(Gap::Malformed);
            }
            if index + 1 == binding.line
                && message.id == binding.message
                && message.role == binding.role
            {
                target = Some(Target {
                    line_start,
                    line,
                    parts: vec![part.text.clone()],
                    text: part.text,
                });
            }
            if !ids.insert(message.id) {
                return Err(Gap::Malformed);
            }
        }
        line_start += line.len();
    }
    if !same_session {
        return Err(Gap::Mismatch);
    }
    target.ok_or(Gap::Mismatch)
}

fn find_target_unified<'a>(
    binding: &Binding,
    bytes: &'a [u8],
    stats: &mut UnifiedStats,
) -> Result<Target<'a>, Gap> {
    let rollout = parse_unified_rollout(
        bytes,
        UnifiedRules {
            max_id_len: 128,
            max_text_bytes: None,
            reject_blank_text: false,
        },
        stats,
    )
    .map_err(|err| match err {
        UnifiedError::Limit => Gap::Limit,
        UnifiedError::Malformed => Gap::Malformed,
    })?;
    if rollout.session_id != binding.session {
        return Err(Gap::Mismatch);
    }
    for message in rollout.messages {
        if message.line == binding.line && message.role == binding.role {
            let id_matches = match &message.id {
                Some(id) => id == &binding.message,
                None => binding.message == format!("l:{}:{}", binding.revision, message.line),
            };
            if id_matches {
                return Ok(Target {
                    line_start: message.line_start,
                    line: message.line_raw,
                    parts: message.parts,
                    text: message.text,
                });
            }
        }
    }
    Err(Gap::Mismatch)
}

// Each validated message part has exactly one key named "text", and no outer
// object carries that key. Walk whole JSON strings so escaped keys work and
// quoted material inside values cannot match.
fn text_starts(line: &[u8]) -> Result<Vec<usize>, Gap> {
    let mut starts = Vec::new();
    let mut rest = line;
    while let Some(pos) = rest.iter().position(|&b| b == b'"') {
        let mut tokens = serde_json::Deserializer::from_slice(&rest[pos..]).into_iter::<String>();
        let token = tokens
            .next()
            .ok_or(Gap::Malformed)?
            .map_err(|_| Gap::Malformed)?;
        rest = rest[pos + tokens.byte_offset()..].trim_ascii_start();
        if token == "text"
            && let Some(value) = rest.strip_prefix(b":")
        {
            let after_colon = value.trim_ascii_start();
            let body = after_colon.strip_prefix(b"\"").ok_or(Gap::Malformed)?;
            starts.push(line.len() - body.len());
            let mut vals = serde_json::Deserializer::from_slice(after_colon).into_iter::<String>();
            let _ = vals
                .next()
                .ok_or(Gap::Malformed)?
                .map_err(|_| Gap::Malformed)?;
            rest = &after_colon[vals.byte_offset()..];
        }
    }
    Ok(starts)
}

impl Target<'_> {
    fn literal_range(&self, start: usize, end: usize, selected: &str) -> Result<[usize; 2], Gap> {
        let mut offset = 0usize;
        let mut chosen = None;
        for (idx, part) in self.parts.iter().enumerate() {
            let part_end = offset + part.len();
            if start >= offset && end <= part_end {
                chosen = Some((idx, start - offset, part.as_str()));
                break;
            }
            offset = part_end + 1;
        }
        let Some((part_idx, rel_start, part_text)) = chosen else {
            return Err(Gap::NotLiteral);
        };
        let starts = text_starts(self.line.as_bytes())?;
        if starts.len() != self.parts.len() {
            return Err(Gap::Malformed);
        }
        let line = self.line.as_bytes();
        let mut raw = &line[starts[part_idx]..];
        // Walk the decoded prefix in lockstep with the original spelling.
        // A supplementary scalar occupies two escaped UTF-16 units or four
        // literal UTF-8 bytes. Serde already validated every escape.
        for ch in part_text[..rel_start].chars() {
            let width = match raw {
                [b'\\', b'u', ..] => 6 * ch.len_utf16(),
                [b'\\', ..] => 2,
                _ => ch.len_utf8(),
            };
            raw = raw.get(width..).ok_or(Gap::Malformed)?;
        }
        if selected.contains('\\') || !raw.starts_with(selected.as_bytes()) {
            return Err(Gap::NotLiteral);
        }
        let begin = self.line_start + line.len() - raw.len();
        Ok([begin, begin + selected.len()])
    }
}

/// Check exactly one supplied candidate against a trusted external reference
/// using the strict profile.
///
/// Candidate count is checked before matching any metadata. All records must
/// conform, including those after the target. Only literal spans yield offsets.
pub fn check_bytes(binding: &Binding, candidates: &[Candidate<'_>]) -> Result<Offsets, Gap> {
    check_bytes_with_profile(binding, candidates, RolloutProfile::Strict)
}

/// Check exactly one supplied candidate against a trusted external reference
/// using the selected rollout profile.
///
/// Candidate count is checked before matching any metadata. All records must
/// conform, including those after the target. Only literal spans yield offsets.
pub fn check_bytes_with_profile(
    binding: &Binding,
    candidates: &[Candidate<'_>],
    profile: RolloutProfile,
) -> Result<Offsets, Gap> {
    check_bytes_with_telemetry(binding, candidates, profile).0
}

/// Check exactly one supplied candidate against a trusted external reference
/// using the selected rollout profile and return closed operational telemetry.
pub fn check_bytes_with_telemetry(
    binding: &Binding,
    candidates: &[Candidate<'_>],
    profile: RolloutProfile,
) -> (Result<Offsets, Gap>, VerifyTelemetry) {
    let mut file_bytes = 0usize;
    let mut stats = UnifiedStats::default();
    let result = (|| -> Result<Offsets, Gap> {
        let candidate = match candidates {
            [] => return Err(Gap::Missing),
            [one] => one,
            _ => return Err(Gap::Ambiguous),
        };
        file_bytes = candidate.bytes.len();
        binding.validate()?;
        if candidate.origin != binding.origin || candidate.revision != binding.revision {
            return Err(Gap::Mismatch);
        }
        let target = match profile {
            RolloutProfile::Strict => {
                find_target_strict(binding, candidate.bytes, &mut stats.scanned_lines)?
            }
            RolloutProfile::Unified => find_target_unified(binding, candidate.bytes, &mut stats)?,
        };
        let selected = target
            .text
            .get(binding.start..binding.end)
            .ok_or(Gap::Mismatch)?;
        if digest(candidate.bytes) != binding.file_sha256
            || digest(target.text.as_bytes()) != binding.content_sha256
            || digest(selected.as_bytes()) != binding.span_sha256
        {
            return Err(Gap::Mismatch);
        }
        Ok(Offsets {
            line: binding.line,
            decoded: [binding.start, binding.end],
            raw: target.literal_range(binding.start, binding.end, selected)?,
        })
    })();
    let outcome = match &result {
        Ok(_) => VerifyOutcome::BytesMatch,
        Err(gap) => VerifyOutcome::from(*gap),
    };
    let telemetry = VerifyTelemetry {
        schema: 1,
        profile,
        candidate_count: candidates.len(),
        scanned_lines: stats.scanned_lines,
        file_bytes,
        rows_skipped_non_message: stats.skipped.total(),
        rows_skipped_by_kind: stats.skipped,
        outcome,
    };
    (result, telemetry)
}
