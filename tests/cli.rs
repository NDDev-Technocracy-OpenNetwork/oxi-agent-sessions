mod fixtures;

use oxi_agent_sessions::codex::{BindTelemetry, ImportTelemetry, VerifyTelemetry};
use oxi_agent_sessions::{
    Anchor, AnchorKind, Mode, QueryGap, QueryTelemetry, Response, SelectionOutcome, Status,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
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

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

fn assert_closed_telemetry_json(stderr: &[u8], allowed_enums: &[&str], canaries: &[&str]) -> Value {
    let text = std::str::from_utf8(stderr).expect("telemetry must be valid UTF-8");
    assert!(text.ends_with('\n'), "telemetry must end with LF");
    let line = &text[..text.len() - 1];
    assert!(
        !line.contains('\n') && !line.contains('\r'),
        "telemetry must be one compact JSON line: {text:?}"
    );
    assert!(line.is_ascii(), "telemetry must contain ASCII only: {line}");
    assert!(
        !line.contains('/'),
        "telemetry must contain zero path separators: {line}"
    );
    let lower = line.to_ascii_lowercase();
    for (index, canary) in canaries.iter().enumerate() {
        assert!(
            !line.contains(canary) && !lower.contains(&canary.to_ascii_lowercase()),
            "telemetry leaked canary index {index}"
        );
    }

    fn check_value(key: Option<&str>, value: &Value, allowed_enums: &[&str]) {
        match value {
            Value::Null => assert_eq!(key, Some("gap"), "unexpected null for key {key:?}"),
            Value::Bool(_) => {}
            Value::Number(num) => assert!(num.is_u64(), "expected unsigned integer for {key:?}"),
            Value::String(s) => assert!(
                allowed_enums.contains(&s.as_str()),
                "unexpected string token {s:?} for key {key:?}"
            ),
            Value::Object(map) => {
                if key == Some("rows_skipped_by_kind") {
                    for (sub_k, sub_v) in map {
                        assert!(
                            sub_v.as_u64().is_some(),
                            "rows_skipped_by_kind.{sub_k} must be an unsigned integer"
                        );
                    }
                } else {
                    assert!(key.is_none(), "unexpected nested object at {key:?}");
                    for (k, v) in map {
                        check_value(Some(k.as_str()), v, allowed_enums);
                    }
                }
            }
            Value::Array(_) => panic!("unexpected array for key {key:?}"),
        }
    }

    let parsed: Value = serde_json::from_str(line).unwrap();
    assert!(parsed.is_object());
    check_value(None, &parsed, allowed_enums);
    parsed
}

#[test]
fn cli_telemetry_is_opt_in_byte_exact_and_silent_on_errors() {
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
            let valid_at = request.valid_at.to_string();
            let known_at = request.known_at.to_string();
            let base_args = [
                command,
                "--project",
                &request.project,
                "--scope",
                &request.scope,
                option,
                value,
                "--valid-at",
                &valid_at,
                "--known-at",
                &known_at,
            ];
            let without = invoke(&base_args, input.as_bytes());
            assert!(without.status.success());
            assert!(without.stderr.is_empty());

            let with_args = [&base_args[..], &["--emit-telemetry"]].concat();
            let with = invoke(&with_args, input.as_bytes());
            assert!(with.status.success());
            assert_eq!(with.stdout, without.stdout, "stdout must be byte-identical");

            let resp: Response = serde_json::from_slice(&with.stdout).unwrap();
            let tel: QueryTelemetry = serde_json::from_slice(&with.stderr).unwrap();
            assert_eq!(tel.schema, 1);
            assert_eq!(tel.mode, mode);
            assert_eq!(
                tel.anchor_kind,
                match request.anchor {
                    Anchor::Id(_) => AnchorKind::Id,
                    Anchor::Text(_) => AnchorKind::Text,
                }
            );
            assert_eq!(tel.scanned_rows, resp.work.scanned);
            assert_eq!(tel.reads, resp.work.reads);
            assert_eq!(tel.evidence_bytes, resp.work.evidence_bytes);
            assert_eq!(tel.evidence_count, resp.evidence.len());
            assert_eq!(tel.status, resp.status);
            assert_eq!(tel.complete, resp.complete);
        }
    }

    // Punctuation fallback emits fallback_used=true on search with byte-identical stdout.
    let fb_input = r#"{"type":"event","event":{"id":"n1","source":"loom","native":"n1","revision":1,"project":"glaze","scope":"kiln","kind":"note","role":"user","effective":1,"seen":1,"text":"Use ochre?"}}"#;
    let fb_base = [
        "search",
        "--project",
        "glaze",
        "--scope",
        "kiln",
        "--query",
        "ochre",
    ];
    let fb_without = invoke(&fb_base, format!("{fb_input}\n").as_bytes());
    let fb_with = invoke(
        &[&fb_base[..], &["--emit-telemetry"]].concat(),
        format!("{fb_input}\n").as_bytes(),
    );
    assert!(fb_without.status.success() && fb_without.stderr.is_empty());
    assert!(fb_with.status.success() && fb_with.stdout == fb_without.stdout);
    let fb_tel: QueryTelemetry = serde_json::from_slice(&fb_with.stderr).unwrap();
    assert_eq!(fb_tel.selection_outcome, SelectionOutcome::SearchCandidates);
    assert_eq!(fb_tel.candidates_ranked, 1);
    assert!(fb_tel.fallback_used);
    assert_eq!(fb_tel.gap, None);

    // Exit 2 errors with --emit-telemetry MUST keep stderr empty and stdout byte-identical!
    for (args, input, code) in [
        (
            [TRACE, &["--max-reads", "0", "--emit-telemetry"]].concat(),
            DAWN.as_bytes(),
            "invalid_query",
        ),
        (
            [TRACE, &["--emit-telemetry"]].concat(),
            b"".as_slice(),
            "invalid_input",
        ),
        (
            [
                TRACE,
                &[
                    "--generation",
                    "0000000000000000000000000000000000000000000000000000000000000000",
                    "--emit-telemetry",
                ],
            ]
            .concat(),
            DAWN.as_bytes(),
            "stale_generation",
        ),
    ] {
        reject(&args, input, code);
    }

    // Closed stderr pipe on opted-in search/trace returns non-zero failure.
    #[cfg(unix)]
    {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let mut child = Command::new(BIN)
            .args([TRACE, &["--emit-telemetry"]].concat())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(writer)
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(DAWN.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success());
    }
}

#[test]
fn telemetry_redaction_canaries_never_leak_across_all_five_subcommands() {
    let session_uuid = "deadbeef-1234-4567-89ab-cdef01234567";
    let origin = "Canary-9";
    let project = "canary-proj-77";
    let scope = "canary-scope-88";
    let query_canary = "canaryquerytoken";
    let event_id_canary = "canary-event-id-99";
    let msg_id_canary = "canary-msg-id-44";
    let cwd_canary = "/canary/secret/path";
    let branch_canary = "canary-branch-55";
    let text_canary = "canarytextsecret";
    let canaries = [
        session_uuid,
        "deadbeef",
        origin,
        project,
        scope,
        query_canary,
        event_id_canary,
        msg_id_canary,
        cwd_canary,
        "canary",
        branch_canary,
        text_canary,
        "café",
        "雪",
    ];

    let query_enums = [
        "search",
        "trace",
        "id",
        "text",
        "exact_id",
        "search_candidates",
        "unique_question",
        "ambiguous_question_tie",
        "fallback_non_question",
        "no_match",
        "candidates",
        "supported",
        "unknown",
        "conflict",
        "read_limit",
        "byte_limit",
        "missing_evidence",
        "missing_question",
        "ambiguous_question",
        "ambiguous_match",
        "no_direct_reply",
        "invalid_precedence",
    ];
    let codex_enums = [
        "strict",
        "unified",
        "ok",
        "invalid_options",
        "invalid_input",
        "limit",
        "bytes_match",
        "missing",
        "ambiguous",
        "invalid_binding",
        "malformed",
        "mismatch",
        "not_literal",
    ];

    // 1 & 2. `search` and `trace` with canaries in project, scope, event ID, text, and query.
    let snapshot_jsonl = format!(
        concat!(
            r#"{{"type":"event","event":{{"id":"{eid}","source":"loom:{origin}","native":"{eid}","revision":1,"project":"{project}","scope":"{scope}","kind":"question","role":"user","effective":1,"seen":1,"text":"{query} {text} café 雪 {cwd}"}}}}"#,
            "\n",
            r#"{{"type":"event","event":{{"id":"canary-reply-id","source":"loom:{origin}","native":"canary-reply-id","revision":1,"project":"{project}","scope":"{scope}","kind":"reply","role":"owner","effective":2,"seen":2,"text":"Answer {text}","reply_to":"{eid}"}}}}"#,
            "\n",
            r#"{{"type":"witness","id":"canary-reply-id","actor":"owner","delivery":"direct","seen":2}}"#,
            "\n",
        ),
        eid = event_id_canary,
        origin = origin,
        project = project,
        scope = scope,
        query = query_canary,
        text = text_canary,
        cwd = cwd_canary,
    );
    for cmd in ["search", "trace"] {
        let out = invoke(
            &[
                cmd,
                "--project",
                project,
                "--scope",
                scope,
                "--query",
                query_canary,
                "--emit-telemetry",
            ],
            snapshot_jsonl.as_bytes(),
        );
        assert!(out.status.success(), "{cmd}: {out:?}");
        let val = assert_closed_telemetry_json(&out.stderr, &query_enums, &canaries);
        let tel: QueryTelemetry = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(tel.schema, 1);
        assert_eq!(tel.gap, None);
        if cmd == "search" {
            assert_eq!(tel.selection_outcome, SelectionOutcome::SearchCandidates);
            assert_eq!(tel.status, Status::Candidates);
        } else {
            assert_eq!(tel.selection_outcome, SelectionOutcome::UniqueQuestion);
            assert_eq!(tel.status, Status::Supported);
        }
        let mut with_extra = val;
        with_extra["unknown_key"] = json!(1);
        assert!(serde_json::from_value::<QueryTelemetry>(with_extra).is_err());
    }
    let miss_out = invoke(
        &[
            "trace",
            "--project",
            project,
            "--scope",
            scope,
            "--query",
            "canaryabsentquery",
            "--emit-telemetry",
        ],
        snapshot_jsonl.as_bytes(),
    );
    assert!(miss_out.status.success());
    assert_closed_telemetry_json(&miss_out.stderr, &query_enums, &canaries);
    let miss_tel: QueryTelemetry = serde_json::from_slice(&miss_out.stderr).unwrap();
    assert_eq!(miss_tel.gap, Some(QueryGap::NoMatch));
    assert_eq!(miss_tel.selection_outcome, SelectionOutcome::NoMatch);

    // Build a unified Codex rollout stuffed with canaries in session UUID, cwd, git_branch,
    // message ID, message text (with non-ASCII), and skipped rows.
    let rollout = format!(
        concat!(
            r#"{{"timestamp":"2026-06-15T10:00:00.000Z","type":"session_meta","payload":{{"id":"{sid}","session_id":"{sid}","cwd":"{cwd}","git_branch":"{branch}"}}}}"#,
            "\n",
            r#"{{"timestamp":"2026-06-15T10:00:01Z","type":"turn_context","payload":{{"cwd":"{cwd}/turn"}}}}"#,
            "\n",
            r#"{{"timestamp":"2026-06-15T10:00:02Z","type":"response_item","payload":{{"type":"message","role":"developer","content":[{{"type":"input_text","text":"dev {text}"}}]}}}}"#,
            "\n",
            r#"{{"timestamp":"2026-06-15T10:00:03Z","type":"response_item","payload":{{"type":"message","id":"{mid}","role":"user","content":[{{"type":"input_text","text":"{query} {text} café 雪"}}]}}}}"#,
            "\n",
            r#"{{"timestamp":"2026-06-15T10:00:04Z","type":"response_item","payload":{{"type":"reasoning","summary":[{{"type":"summary_text","text":"reason {text}"}}]}}}}"#,
            "\n",
            r#"{{"timestamp":"2026-06-15T10:00:05Z","type":"response_item","payload":{{"type":"function_call","name":"canary_fn","arguments":"{{\"p\":\"{cwd}\"}}","call_id":"canary-call"}}}}"#,
            "\n",
            r#"{{"timestamp":"2026-06-15T10:00:06Z","type":"response_item","payload":{{"type":"function_call_output","call_id":"canary-call","output":"out {cwd}"}}}}"#,
            "\n",
            r#"{{"timestamp":"2026-06-15T10:00:07Z","type":"event_msg","payload":{{"type":"canary_event","note":"{branch}"}}}}"#,
            "\n",
            r#"{{"timestamp":"2026-06-15T10:00:08Z","type":"response_item","payload":{{"type":"message","id":"canary-reply-msg","role":"assistant","content":[{{"type":"output_text","text":"Reply {text}"}}]}}}}"#,
            "\n",
        ),
        sid = session_uuid,
        cwd = cwd_canary,
        branch = branch_canary,
        mid = msg_id_canary,
        query = query_canary,
        text = text_canary,
    );
    let file_sha = sha256_hex(rollout.as_bytes());
    let msg_text = format!("{query_canary} {text_canary} café 雪");
    let msg_sha = sha256_hex(msg_text.as_bytes());
    let reply_text = format!("Reply {text_canary}");
    let reply_sha = sha256_hex(reply_text.as_bytes());

    // 3. `import-codex --profile unified --emit-telemetry`.
    let import_out = invoke(
        &[
            "import-codex",
            "--origin",
            origin,
            "--revision",
            "1",
            "--project",
            project,
            "--scope",
            scope,
            "--tick",
            "10",
            "--profile",
            "unified",
            "--emit-telemetry",
        ],
        rollout.as_bytes(),
    );
    assert!(import_out.status.success(), "{import_out:?}");
    let import_val = assert_closed_telemetry_json(&import_out.stderr, &codex_enums, &canaries);
    let import_tel: ImportTelemetry = serde_json::from_slice(&import_out.stderr).unwrap();
    assert_eq!(import_tel.total_lines, 9);
    assert_eq!(import_tel.messages_emitted, 2);
    assert_eq!(import_tel.rows_skipped_non_message, 6);
    let mut bad_imp = import_val.clone();
    bad_imp["extra"] = json!(0);
    assert!(serde_json::from_value::<ImportTelemetry>(bad_imp).is_err());
    let mut bad_skip = import_val;
    bad_skip["rows_skipped_by_kind"]["extra"] = json!(0);
    assert!(serde_json::from_value::<ImportTelemetry>(bad_skip).is_err());

    // 4. `verify-codex` with `"emit_telemetry": true`.
    let span_start = 0usize;
    let span_end = query_canary.len();
    let verify_header = json!({
        "schema": 1,
        "profile": "unified",
        "emit_telemetry": true,
        "binding": {
            "origin": origin,
            "revision": 1,
            "session": session_uuid,
            "message": msg_id_canary,
            "role": "user",
            "line": 4,
            "start": span_start,
            "end": span_end,
            "file_sha256": file_sha,
            "content_sha256": msg_sha,
            "span_sha256": sha256_hex(query_canary.as_bytes()),
        },
        "candidates": [{"origin": origin, "revision": 1}],
    });
    let verify_in = [
        verify_header.to_string().as_bytes(),
        b"\n",
        rollout.as_bytes(),
    ]
    .concat();
    let verify_out = invoke(&["verify-codex"], &verify_in);
    assert!(verify_out.status.success(), "{verify_out:?}");
    let mut verify_val = assert_closed_telemetry_json(&verify_out.stderr, &codex_enums, &canaries);
    let verify_tel: VerifyTelemetry = serde_json::from_slice(&verify_out.stderr).unwrap();
    assert_eq!(verify_tel.scanned_lines, 9);
    assert_eq!(verify_tel.rows_skipped_non_message, 6);
    verify_val["extra"] = json!(0);
    assert!(serde_json::from_value::<VerifyTelemetry>(verify_val).is_err());

    // 5. `bind-codex` with `"emit_telemetry": true`.
    let bind_header = json!({
        "schema": 1,
        "profile": "unified",
        "emit_telemetry": true,
        "origin": origin,
        "revision": 1,
        "project": project,
        "scope": scope,
        "tick": 10,
        "file_sha256": file_sha,
        "links": [
            {"line": 4, "content_sha256": msg_sha, "kind": "question"},
            {"line": 9, "content_sha256": reply_sha, "kind": "reply", "reply_to_line": 4}
        ]
    });
    let bind_in = [
        bind_header.to_string().as_bytes(),
        b"\n",
        rollout.as_bytes(),
    ]
    .concat();
    let bind_out = invoke(&["bind-codex"], &bind_in);
    assert!(bind_out.status.success(), "{bind_out:?}");
    let mut bind_val = assert_closed_telemetry_json(&bind_out.stderr, &codex_enums, &canaries);
    let bind_tel: BindTelemetry = serde_json::from_slice(&bind_out.stderr).unwrap();
    assert_eq!(bind_tel.total_lines, 9);
    assert_eq!(bind_tel.messages_emitted, 2);
    assert_eq!(bind_tel.rows_skipped_non_message, 6);
    assert_eq!(bind_tel.structural_links_applied, 2);
    bind_val["extra"] = json!(0);
    assert!(serde_json::from_value::<BindTelemetry>(bind_val).is_err());
}
