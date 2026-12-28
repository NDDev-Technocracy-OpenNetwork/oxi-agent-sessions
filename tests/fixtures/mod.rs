//! Only the JSON Lines and query parameters cross the product boundary.

use oxi_agent_sessions::{Anchor, Mode, Request, Response, Status};
use serde::Deserialize;
use std::collections::BTreeSet;

pub const READS: usize = 6;
pub const BYTES: usize = 8192;

const INPUTS: [(&str, &str); 12] = [
    ("dawn", include_str!("../../fixtures/dawn.jsonl")),
    ("sand", include_str!("../../fixtures/sand.jsonl")),
    ("water", include_str!("../../fixtures/water.jsonl")),
    ("clay", include_str!("../../fixtures/clay.jsonl")),
    ("ash", include_str!("../../fixtures/ash.jsonl")),
    ("salt", include_str!("../../fixtures/salt.jsonl")),
    ("tide", include_str!("../../fixtures/tide.jsonl")),
    ("wind", include_str!("../../fixtures/wind.jsonl")),
    ("ice", include_str!("../../fixtures/ice.jsonl")),
    ("fire", include_str!("../../fixtures/fire.jsonl")),
    ("pearl", include_str!("../../fixtures/pearl.jsonl")),
    ("stone", include_str!("../../fixtures/stone.jsonl")),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub name: String,
    pub anchor: Anchor,
    project: String,
    scope: String,
    valid_at: u64,
    known_at: u64,
    pub status: Status,
    pub current: Option<String>,
    pub required: Vec<String>,
}

pub fn cases() -> impl Iterator<Item = (Case, &'static str)> {
    let cases: Vec<Case> = serde_json::from_str(include_str!("../../fixtures/gold.json")).unwrap();
    assert_eq!(cases.len(), INPUTS.len());
    cases.into_iter().zip(INPUTS).map(|(case, (name, input))| {
        assert_eq!(case.name, name);
        (case, input)
    })
}

impl Case {
    pub fn request(&self, mode: Mode) -> Request {
        Request {
            mode,
            anchor: self.anchor.clone(),
            project: self.project.clone(),
            scope: self.scope.clone(),
            valid_at: self.valid_at,
            known_at: self.known_at,
            max_reads: READS,
            max_bytes: BYTES,
            expected_generation: None,
        }
    }

    pub fn check(&self, mode: Mode, response: &Response) {
        let case = &self.name;
        assert_eq!(response.schema, 1, "{case}");
        let ids: Vec<_> = response
            .evidence
            .iter()
            .map(|c| c.event.id.as_str())
            .collect();
        let bytes = serde_json::to_vec(&response.evidence).unwrap().len();
        assert_eq!(response.work.evidence_bytes, bytes, "{case}");
        assert_eq!(response.work.reads, 1 + ids.len(), "{case}");
        assert!(bytes <= BYTES && response.work.reads <= READS, "{case}");
        match mode {
            Mode::Search => {
                assert_eq!(response.status, Status::Candidates, "{case}");
                assert_eq!(response.current, None, "{case}");
                match &self.anchor {
                    Anchor::Text(_) => assert_eq!(ids, ["q", "n", "u"], "{case}"),
                    Anchor::Id(id) => assert_eq!(ids, [id.as_str()], "{case}"),
                }
            }
            Mode::Trace => {
                assert_eq!(response.status, self.status, "{case}");
                assert_eq!(response.current, self.current, "{case}");
                let expected: BTreeSet<_> = self.required.iter().map(String::as_str).collect();
                assert_eq!(ids.len(), expected.len(), "{case}");
                assert_eq!(ids.into_iter().collect::<BTreeSet<_>>(), expected, "{case}");
                if self.status == Status::Unknown {
                    assert!(response.gap.is_some(), "{case}");
                }
                if self.status == Status::Supported {
                    assert!(response.complete && response.gap.is_none(), "{case}");
                }
            }
        }
    }
}
