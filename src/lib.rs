//! Evidence retrieval over explicitly supplied fictional records.
//!
//! A snapshot contains one caller's complete authorized input. No discovery,
//! network, durable storage or identity verification happens here.

pub mod codex;
mod query;
mod replay;
mod wire;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_RECORDS: usize = 4096;
pub const MAX_TEXT: usize = 8192;
pub const MAX_INPUT: usize = 8 * 1024 * 1024;
pub const MAX_LINE: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Record {
    Event {
        event: Box<Event>,
    },
    Witness {
        id: String,
        actor: Actor,
        delivery: Delivery,
        seen: u64,
    },
    Withdraw {
        id: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Actor {
    Owner,
    Agent,
    Tool,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Direct,
    Relay,
    Automation,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Question,
    Reply,
    Note,
    Quote,
    Commit,
    Review,
    Merge,
}

/// Immutable occurrence. IDs are unique across the input, including revisions.
/// A source names an origin device and adapter namespace. Ticks are fictional.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub id: String,
    pub source: String,
    pub native: String,
    pub revision: u32,
    pub project: String,
    pub scope: String,
    #[serde(deserialize_with = "wire::label")]
    pub kind: Kind,
    pub role: String,
    pub effective: u64,
    pub seen: u64,
    pub text: String,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub cites: Vec<String>,
    #[serde(default)]
    pub corrects: Option<String>,
    #[serde(default)]
    pub supersedes: Option<String>,
    #[serde(default)]
    pub mirror_of: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    Text(String),
    Id(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Search,
    Trace,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub mode: Mode,
    pub anchor: Anchor,
    pub project: String,
    pub scope: String,
    pub valid_at: u64,
    pub known_at: u64,
    pub max_reads: usize,
    pub max_bytes: usize,
    pub expected_generation: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Candidates,
    Supported,
    Unknown,
    Conflict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorKind {
    Id,
    Text,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionOutcome {
    ExactId,
    SearchCandidates,
    UniqueQuestion,
    AmbiguousQuestionTie,
    FallbackNonQuestion,
    NoMatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryGap {
    NoMatch,
    ReadLimit,
    ByteLimit,
    MissingEvidence,
    MissingQuestion,
    AmbiguousQuestion,
    AmbiguousMatch,
    NoDirectReply,
    InvalidPrecedence,
}

impl QueryGap {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NoMatch => "no_match",
            Self::ReadLimit => "read_limit",
            Self::ByteLimit => "byte_limit",
            Self::MissingEvidence => "missing_evidence",
            Self::MissingQuestion => "missing_question",
            Self::AmbiguousQuestion => "ambiguous_question",
            Self::AmbiguousMatch => "ambiguous_match",
            Self::NoDirectReply => "no_direct_reply",
            Self::InvalidPrecedence => "invalid_precedence",
        }
    }
}

/// Closed numeric and enum counters for one completed query.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryTelemetry {
    pub schema: u8,
    pub mode: Mode,
    pub anchor_kind: AnchorKind,
    pub scanned_rows: usize,
    pub candidates_ranked: usize,
    pub components_considered: usize,
    pub question_components_matched: usize,
    pub selection_outcome: SelectionOutcome,
    pub reads: usize,
    pub evidence_bytes: usize,
    pub evidence_count: usize,
    pub status: Status,
    pub gap: Option<QueryGap>,
    pub complete: bool,
    pub fallback_used: bool,
}

/// A citation spans the entire UTF-8 text at [0, end). Digest covers those bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    pub event: Event,
    pub actor: Actor,
    pub delivery: Delivery,
    pub witnessed_at: Option<u64>,
    pub start: usize,
    pub end: usize,
    pub sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Work {
    pub reads: usize,
    pub evidence_bytes: usize,
    pub scanned: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub schema: u8,
    pub generation: String,
    pub status: Status,
    pub current: Option<String>,
    pub complete: bool,
    pub gap: Option<String>,
    pub evidence: Vec<Citation>,
    pub work: Work,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Error {
    InvalidRecord,
    Collision,
    InvalidQuery,
    StaleGeneration,
    Limit,
    InvalidInput,
}

#[derive(Default)]
pub struct Snapshot {
    events: BTreeMap<String, Event>,
    witnesses: BTreeMap<String, (Actor, Delivery, u64)>,
    withdrawn: BTreeSet<String>,
    generation: String,
}

// The replay layer owns visibility. A missing dependency never carries an ID
// into a response. A blocked predecessor cannot regain authority.
struct View<'a> {
    rows: BTreeMap<String, Visible<'a>>,
    blocked: BTreeSet<String>,
}

// View construction can borrow the original event unless a link needs
// redaction or normalization. Only a charged attempt builds a citation.
struct Visible<'a> {
    event: Cow<'a, Event>,
    actor: Actor,
    delivery: Delivery,
    witnessed_at: Option<u64>,
}

#[cfg(test)]
thread_local! {
    static MATERIALIZED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Visible<'_> {
    fn materialize(&self) -> Citation {
        #[cfg(test)]
        MATERIALIZED.set(MATERIALIZED.get() + 1);
        Citation {
            event: self.event.as_ref().clone(),
            actor: self.actor,
            delivery: self.delivery,
            witnessed_at: self.witnessed_at,
            start: 0,
            end: self.event.text.len(),
            sha256: digest(self.event.text.as_bytes()),
        }
    }
}

fn digest(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(hex, "{byte:02x}").expect("writing to a string");
    }
    hex
}

impl Snapshot {
    pub fn generation(&self) -> &str {
        &self.generation
    }

    pub fn query(&self, request: &Request) -> Result<Response, Error> {
        self.query_with_telemetry(request)
            .map(|(response, _)| response)
    }

    pub fn query_with_telemetry(
        &self,
        request: &Request,
    ) -> Result<(Response, QueryTelemetry), Error> {
        if request
            .expected_generation
            .as_ref()
            .is_some_and(|g| g != &self.generation)
        {
            return Err(Error::StaleGeneration);
        }
        if !replay::identifier(&request.project)
            || !replay::identifier(&request.scope)
            || request.max_reads == 0
            || request.max_reads > MAX_RECORDS
            || request.max_bytes < 2
            || request.max_bytes > MAX_INPUT
            || match &request.anchor {
                Anchor::Id(id) => !replay::identifier(id),
                Anchor::Text(s) => s.trim().is_empty() || s.len() > MAX_TEXT,
            }
        {
            return Err(Error::InvalidQuery);
        }
        let view = self.view(request);
        Ok(query::evaluate_with_telemetry(
            &view,
            request,
            &self.generation,
        ))
    }
}
