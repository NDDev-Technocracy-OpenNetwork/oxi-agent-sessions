//! Import a fictional Codex rollout or check a literal span in a supplied file.
//!
//! Byte equality depends on an independently trusted binding. It establishes
//! neither identity nor authorization, access, freshness or decision authority.

use crate::digest;
use serde::de::{DeserializeOwned, MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use std::marker::PhantomData;

mod import;
pub use import::{ImportError, ImportOptions, Imported, Location, import_rollout};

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

fn sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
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
    text: String,
}

fn find_target<'a>(binding: &Binding, bytes: &'a [u8]) -> Result<Target<'a>, Gap> {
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

// The validated message has exactly one key named "text". Walk whole JSON
// strings so escaped keys work and quoted material inside values cannot match.
fn text_start(line: &[u8]) -> Result<usize, Gap> {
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
            let body = value
                .trim_ascii_start()
                .strip_prefix(b"\"")
                .ok_or(Gap::Malformed)?;
            return Ok(line.len() - body.len());
        }
    }
    Err(Gap::Malformed)
}

impl Target<'_> {
    fn literal_range(&self, start: usize, selected: &str) -> Result<[usize; 2], Gap> {
        let line = self.line.as_bytes();
        let mut raw = &line[text_start(line)?..];
        // Walk the decoded prefix in lockstep with the original spelling.
        // A supplementary scalar occupies two escaped UTF-16 units or four
        // literal UTF-8 bytes. Serde already validated every escape.
        for ch in self.text[..start].chars() {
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

/// Check exactly one supplied candidate against a trusted external reference.
///
/// Candidate count is checked before matching any metadata. All records must
/// conform, including those after the target. Only literal spans yield offsets.
pub fn check_bytes(binding: &Binding, candidates: &[Candidate<'_>]) -> Result<Offsets, Gap> {
    let candidate = match candidates {
        [] => return Err(Gap::Missing),
        [one] => one,
        _ => return Err(Gap::Ambiguous),
    };
    binding.validate()?;
    if candidate.origin != binding.origin || candidate.revision != binding.revision {
        return Err(Gap::Mismatch);
    }
    let target = find_target(binding, candidate.bytes)?;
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
        raw: target.literal_range(binding.start, selected)?,
    })
}
