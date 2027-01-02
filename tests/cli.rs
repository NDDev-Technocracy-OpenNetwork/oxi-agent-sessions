mod fixtures;

use oxi_agent_sessions::{Anchor, Mode, Response, Status};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_oxi-agent-sessions");
const TRACE: &[&str] = &[
    "trace",
    "--project",
    "glaze",
    "--scope",
    "kiln",
    "--id",
    "a",
];
const DAWN: &str = include_str!("../fixtures/dawn.jsonl");

fn invoke(args: &[&str], input: &[u8]) -> Output {
    let mut child = Command::new(BIN)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

fn success(args: &[&str], input: &str) -> Response {
    let output = invoke(args, input.as_bytes());
    assert!(output.status.success(), "{args:?} {output:?}");
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

fn reject(args: &[&str], input: &[u8], code: &str) {
    let output = invoke(args, input);
    assert_eq!(output.status.code(), Some(2), "{args:?}");
    assert!(output.stderr.is_empty());
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body, json!({"schema": 1, "error": code}));
}

#[test]
fn cli_matches_each_case_with_default_budgets() {
    for (case, input) in fixtures::cases() {
        for mode in [Mode::Search, Mode::Trace] {
            let request = case.request(mode);
            let command = match mode {
                Mode::Search => "search",
                Mode::Trace => "trace",
            };
            let (option, value) = match &request.anchor {
                Anchor::Text(text) => ("--query", text),
                Anchor::Id(id) => ("--id", id),
            };
            let response = success(
                &[
                    command,
                    "--project",
                    &request.project,
                    "--scope",
                    &request.scope,
                    option,
                    value,
                    "--valid-at",
                    &request.valid_at.to_string(),
                    "--known-at",
                    &request.known_at.to_string(),
                ],
                input,
            );
            case.check(mode, &response);
        }
    }
}

#[test]
fn invalid_requests_and_records_return_only_an_error_code() {
    reject(&TRACE[..5], b"", "invalid_query");
    reject(
        &[TRACE, &["--query", "matte"]].concat(),
        b"",
        "invalid_query",
    );
    reject(
        &[TRACE, &["--max-reads", "0"]].concat(),
        DAWN.as_bytes(),
        "invalid_query",
    );
    for input in [
        b"".as_slice(),
        b"\xff",
        br#"{"type":"withdraw","id":"a","extra":"unexpected"}"#,
        br#"{"type":"withdraw","id":"a"} {"type":"withdraw","id":"b"}"#,
    ] {
        reject(TRACE, input, "invalid_input");
    }
    reject(
        TRACE,
        br#"{"type":"withdraw","id":"bad id"}"#,
        "invalid_record",
    );
    let conflict = DAWN.replace("Use a matte rim.", "Different answer.");
    reject(TRACE, format!("{DAWN}{conflict}").as_bytes(), "collision");
    let oversized = " ".repeat(oxi_agent_sessions::MAX_LINE + 1);
    reject(TRACE, oversized.as_bytes(), "limit");
}

#[test]
fn a_changed_generation_is_an_error_but_a_gap_is_a_response() {
    let first = success(TRACE, DAWN);
    assert_eq!(first.current.as_deref(), Some("a"));
    let pinned = [TRACE, &["--generation", &first.generation]].concat();
    assert_eq!(success(&pinned, DAWN), first);
    let withdrawn = format!("{DAWN}{{\"type\":\"withdraw\",\"id\":\"a\"}}\n");
    reject(&pinned, withdrawn.as_bytes(), "stale_generation");
    let hidden = success(TRACE, &withdrawn);
    assert!(hidden.evidence.is_empty());
    assert_eq!(hidden.status, Status::Unknown);
    assert_eq!(hidden.current, None);
    assert!(hidden.gap.is_some());

    for (option, value, reads) in [("--max-reads", "1", 1), ("--max-bytes", "2", 2)] {
        let response = success(&[TRACE, &[option, value]].concat(), DAWN);
        assert_eq!(response.status, Status::Unknown);
        assert!(response.current.is_none() && response.gap.is_some());
        assert!(!response.complete && response.evidence.is_empty());
        assert_eq!(response.work.reads, reads);
        assert_eq!(response.work.evidence_bytes, 2);
    }
}

#[test]
fn require_named_records_and_plain_string_witness_labels() {
    let exchange = DAWN
        .lines()
        .filter(|line| !line.contains("\"type\":\"witness\""))
        .collect::<Vec<_>>()
        .join("\n");
    for bad in [
        r#"["witness","a","owner","direct",2]"#,
        r#"{"type":"witness","id":"a","actor":{"owner":null},"delivery":"direct","seen":2}"#,
        r#"{"type":"witness","id":"a","actor":"owner","delivery":{"direct":null},"seen":2}"#,
        r#"{"type":{"witness":null},"id":"a","actor":"owner","delivery":"direct","seen":2}"#,
        r#"{"type":"witness","id":"a","actor":"owner","actor":"tool","delivery":"direct","seen":2}"#,
        r#"["withdraw","a"]"#,
        r#"{"type":"event","event":["b","other","b",1,"glaze","kiln","note","user",1,1,"hello"]}"#,
    ] {
        assert!(serde_json::from_str::<oxi_agent_sessions::Record>(bad).is_err());
        reject(
            TRACE,
            format!("{exchange}\n{bad}\n").as_bytes(),
            "invalid_input",
        );
    }
    let malformed = DAWN.replace("\"kind\":\"reply\"", "\"kind\":{\"reply\":null}");
    assert_ne!(malformed, DAWN);
    reject(TRACE, malformed.as_bytes(), "invalid_input");
}

#[test]
fn cli_trace_recovers_past_note_distractor_and_fails_closed_on_ambiguity() {
    let input = concat!(
        r#"{"type":"event","event":{"id":"n_all","source":"loom.console","native":"n_all","revision":1,"project":"glaze","scope":"kiln","kind":"note","role":"user","effective":1,"seen":1,"text":"cobalt rim glaze finish archive notes"}}"#,
        "\n",
        r#"{"type":"event","event":{"id":"q1","source":"loom.console","native":"q1","revision":1,"project":"glaze","scope":"kiln","kind":"question","role":"assistant","effective":1,"seen":1,"text":"cobalt rim option"}}"#,
        "\n",
        r#"{"type":"event","event":{"id":"a1","source":"mill.chat","native":"a1","revision":1,"project":"glaze","scope":"kiln","kind":"reply","role":"user","effective":2,"seen":2,"text":"Use satin.","reply_to":"q1"}}"#,
        "\n",
        r#"{"type":"witness","id":"a1","actor":"owner","delivery":"direct","seen":2}"#,
        "\n",
    );
    let search = success(
        &[
            "search",
            "--project",
            "glaze",
            "--scope",
            "kiln",
            "--query",
            "cobalt rim glaze finish",
        ],
        input,
    );
    let search_ids: Vec<_> = search
        .evidence
        .iter()
        .map(|row| row.event.id.as_str())
        .collect();
    assert_eq!(search_ids, ["n_all", "q1"]);

    let traced = success(
        &[
            "trace",
            "--project",
            "glaze",
            "--scope",
            "kiln",
            "--query",
            "cobalt rim glaze finish",
        ],
        input,
    );
    let trace_ids: Vec<_> = traced
        .evidence
        .iter()
        .map(|row| row.event.id.as_str())
        .collect();
    assert_eq!(traced.status, Status::Supported);
    assert_eq!(traced.current.as_deref(), Some("a1"));
    assert!(traced.complete && traced.gap.is_none());
    assert_eq!(trace_ids, ["q1", "a1"]);
    assert_eq!(traced.work.reads, 3);

    let ambiguous_input = format!(
        "{input}{}\n",
        r#"{"type":"event","event":{"id":"q2","source":"loom.console","native":"q2","revision":1,"project":"glaze","scope":"kiln","kind":"question","role":"assistant","effective":1,"seen":1,"text":"cobalt rim backup"}}"#,
    );
    let output = invoke(
        &[
            "trace",
            "--project",
            "glaze",
            "--scope",
            "kiln",
            "--query",
            "cobalt rim glaze finish",
        ],
        ambiguous_input.as_bytes(),
    );
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["schema"], json!(1));
    assert_eq!(body["status"], json!("unknown"));
    assert_eq!(body["current"], json!(null));
    assert_eq!(body["complete"], json!(false));
    assert_eq!(body["gap"], json!("ambiguous_match"));
    assert_eq!(body["evidence"], json!([]));
    assert_eq!(body["work"]["reads"], json!(1));
    assert_eq!(body["work"]["evidence_bytes"], json!(2));
}
