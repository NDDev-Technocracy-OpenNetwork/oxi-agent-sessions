use oxi_agent_sessions::codex::ImportError::{InvalidInput, InvalidOptions, Limit};
use oxi_agent_sessions::codex::{ImportError, ImportOptions, Imported, Location, import_rollout};
use oxi_agent_sessions::{Actor, Delivery, Event, Kind, Record, Response, Snapshot, Status};
use serde_json::{Value, json};
use std::io::{ErrorKind, Write};
use std::process::{Command, Output, Stdio};

const HEADER: &str = concat!(
    r#"{"timestamp":"2032-03-01T01:00:00.000Z","ordinal":0,"type":"session_meta","payload":{"#,
    r#""id":"65c1ea98-24d1-440b-802f-3eb22975c4b1","session_id":"65c1ea98-24d1-440b-802f-3eb22975c4b1","#,
    r#""timestamp":"2032-02-28T06:00:00.100Z","cwd":"/paper/harbor","originator":"Beacon","#,
    r#""cli_version":"2.5","model_provider":"Kite","source":"cli","history_mode":"paginated","#,
    r#""base_instructions":{"text":""}}}"#,
);
const USER: &str = concat!(
    r#"{"timestamp":"2032-03-01T01:02:03.456Z","ordinal":1,"type":"response_item","payload":{"#,
    r#""type":"message","id":"lamp.1:A_b-2","role":"user","content":["#,
    r#"{"type":"input_text","text":"  Tilt the lantern 7°?\n\"Amber\" \u2605  "}]}}"#,
);
const REPLY: &str = concat!(
    r#"{"timestamp":"2032-02-29T23:59:59.999Z","ordinal":2,"type":"response_item","payload":{"#,
    r#""type":"message","role":"assistant","content":[{"type":"output_text","text":"Keep the lantern level."}]}}"#,
);

// SHA-256 of the three literal lines, including the final LF.
const SHA: &str = "453969d54832cc7cb200b562e24afcf904c6e64c24b89161291be5257bf41b8c";

fn rollout() -> String {
    format!("{HEADER}\n{USER}\n{REPLY}\n")
}

fn options() -> ImportOptions {
    ImportOptions {
        origin: "Bay-7".into(),
        revision: 23,
        project: "harbor".into(),
        scope: "pier".into(),
        tick: 42,
    }
}

fn import(input: impl AsRef<[u8]>) -> Result<Imported, ImportError> {
    import_rollout(input.as_ref(), &options())
}

const BIN: &str = env!("CARGO_BIN_EXE_oxi-agent-sessions");
const IMPORT: &[&str] = &[
    "import-codex",
    "--origin",
    "Bay-7",
    "--revision",
    "23",
    "--project",
    "harbor",
    "--scope",
    "pier",
    "--tick",
    "42",
];

fn run(args: &[&str], bytes: &[u8]) -> Output {
    run_with_stdout(args, bytes, Stdio::piped())
}

fn run_with_stdout(args: &[&str], bytes: &[u8], stdout: Stdio) -> Output {
    let mut child = Command::new(BIN)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(stdout)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // Drain both output pipes while feeding stdin. Invalid options can close it early.
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(bytes));
        let output = child.wait_with_output().unwrap();
        if let Err(error) = writer.join().unwrap() {
            assert!(!output.status.success());
            assert_eq!(error.kind(), ErrorKind::BrokenPipe);
        }
        output
    })
}

fn success(args: &[&str], bytes: &[u8]) -> Vec<u8> {
    let out = run(args, bytes);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    out.stdout
}

fn jsonl(records: &[Record]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for record in records {
        serde_json::to_writer(&mut bytes, record).unwrap();
        bytes.push(b'\n');
    }
    bytes
}

fn note(line: usize, native: &str, role: &str, text: &str) -> Record {
    Record::Event {
        event: Box::new(Event {
            id: format!("c:Bay-7:23:{SHA}:{line}"),
            source: "codex:Bay-7:65c1ea98-24d1-440b-802f-3eb22975c4b1".into(),
            native: native.into(),
            revision: 23,
            project: "harbor".into(),
            scope: "pier".into(),
            kind: Kind::Note,
            role: role.into(),
            effective: 42,
            seen: 42,
            text: text.into(),
            reply_to: None,
            cites: vec![],
            corrects: None,
            supersedes: None,
            mirror_of: None,
        }),
    }
}

#[test]
fn preserves_physical_order_and_raw_byte_spans_across_reversed_timestamps() {
    let input = rollout();
    let first = HEADER.len() + 1;
    let second = first + USER.len() + 1;
    let question = "  Tilt the lantern 7°?\n\"Amber\" ★  ";
    let expected = Imported {
        file_sha256: SHA.into(),
        records: vec![
            note(2, "m:lamp.1:A_b-2", "user", question),
            note(3, "l:23:3", "assistant", "Keep the lantern level."),
        ],
        locations: vec![
            Location {
                line: 2,
                raw: [first, second - 1],
                timestamp: "2032-03-01T01:02:03.456Z".into(),
                message_id: Some("lamp.1:A_b-2".into()),
            },
            Location {
                line: 3,
                raw: [second, input.len() - 1],
                timestamp: "2032-02-29T23:59:59.999Z".into(),
                message_id: None,
            },
        ],
    };
    assert_eq!(import(&input).unwrap(), expected);
    assert_eq!(success(IMPORT, input.as_bytes()), jsonl(&expected.records));
}

fn query(command: &str, records: &[u8]) -> Response {
    let args = [
        command,
        "--project=harbor",
        "--scope=pier",
        "--query=lantern",
    ];
    serde_json::from_slice(&success(&args, records)).unwrap()
}

#[test]
fn search_and_trace_treat_imported_notes_as_unwitnessed() {
    let bytes = success(IMPORT, rollout().as_bytes());
    let search = query("search", &bytes);
    assert_eq!(search.status, Status::Candidates);
    assert_eq!(search.evidence.len(), 2);
    assert_eq!(search.current, None);
    for row in &search.evidence {
        assert_eq!(row.actor, Actor::Unknown);
        assert_eq!(row.delivery, Delivery::Unknown);
        assert_eq!(row.witnessed_at, None);
    }
    let trace = query("trace", &bytes);
    assert_eq!(trace.status, Status::Unknown);
    assert_eq!(trace.gap.as_deref(), Some("missing_question"));
    assert_eq!(trace.current, None);
    assert_eq!(trace.evidence, search.evidence[..1]);
    assert_eq!(trace.generation, search.generation);

    let mut records = import(rollout()).unwrap().records;
    let mut snapshot = Snapshot::default();
    snapshot.apply(&records).unwrap();
    snapshot.apply(&records).unwrap();
    assert_eq!(snapshot.generation(), search.generation);

    // Only the provider ID connects the two revisions for withdrawal.
    let next = ImportOptions {
        revision: 24,
        ..options()
    };
    let changed = rollout().replace("level", "upright");
    records.extend(import_rollout(changed.as_bytes(), &next).unwrap().records);
    for row in search.evidence {
        records.push(Record::Withdraw { id: row.event.id });
    }
    let remaining = query("search", &jsonl(&records));
    assert_ne!(remaining.generation, search.generation);
    assert_eq!(remaining.evidence.len(), 1);
    let event = &remaining.evidence[0].event;
    assert_eq!(event.native, "l:24:3");
    assert_eq!(event.text, "Keep the lantern upright.");
}

fn failure(out: Output, code: i32, name: &str) {
    assert_eq!(out.status.code(), Some(code));
    assert!(out.stdout.is_empty());
    let expected = format!("{{\"schema\":1,\"error\":\"{name}\"}}\n");
    assert_eq!(out.stderr, expected.as_bytes());
}

#[cfg(unix)]
#[test]
fn a_closed_output_pipe_reports_only_an_io_error() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = run_with_stdout(IMPORT, rollout().as_bytes(), writer.into());
    failure(out, 3, "io");
}

#[track_caller]
fn reject(input: impl AsRef<[u8]>, error: ImportError) {
    let bytes = input.as_ref();
    assert_eq!(import(bytes), Err(error));
    let name = match error {
        InvalidInput => "invalid_input",
        InvalidOptions => "invalid_options",
        Limit => "limit",
    };
    failure(run(IMPORT, bytes), 2, name);
}

#[test]
fn rejects_malformed_files_and_incomplete_sessions() {
    reject("", InvalidInput);
    reject(format!("{HEADER}\n"), InvalidInput);
    reject(rollout().trim_end(), InvalidInput);
    reject(rollout().replace('\n', "\r\n"), InvalidInput);
    reject(format!("{}\n", rollout()), InvalidInput);
    reject(format!("{}{{\n", rollout()), InvalidInput);
    let mut bytes = rollout().into_bytes();
    let index = bytes.len() - 10;
    bytes[index] = 0xff;
    reject(bytes, InvalidInput);
}

#[test]
fn header_requires_exact_metadata_and_real_utc_milliseconds() {
    for (from, to) in [
        ("65c1ea98", "65C1EA98"),
        ("2032-02-28", "2031-02-29"),
        ("2032-03-01", "0000-03-01"),
        (".100Z", "Z"),
        ("/paper", "paper"),
        ("Beacon", " "),
        (r#""2.5""#, "2.5"),
        ("Kite", r#"\t"#),
        (r#""cli""#, r#""api""#),
        ("paginated", "full"),
        (r#"{"text":""}"#, r#"[""]"#),
        (r#""text":"""#, r#""text":"read""#),
        (r#""text":"""#, r#""text":"","text":"""#),
        (r#""cwd":"#, r#""extra":0,"cwd":"#),
        (r#""ordinal":0"#, r#""ordinal":1"#),
    ] {
        let input = format!("{}\n{USER}\n", HEADER.replace(from, to));
        assert_eq!(import(input), Err(InvalidInput), "{from}");
    }
    reject(rollout().replacen("65c1ea98", "75c1ea98", 1), InvalidInput);
}

#[test]
fn a_bad_last_message_never_publishes_a_valid_prefix() {
    let prefix = format!("{HEADER}\n{USER}\n");
    for (from, to) in [
        ("2032-02-29T23:59:59.999Z", ""),
        ("2032-02-29", "2100-02-29"),
        ("23:59:59", "23:59:60"),
        (".999Z", "Z"),
        ("response_item", "session_meta"),
        (r#""ordinal":2"#, r#""ordinal":3"#),
        (r#""ordinal":2,"#, ""),
        (r#""ordinal":2"#, r#""ordinal":"2""#),
        (r#""ordinal":2"#, r#""ordinal":2,"\u006frdinal":2"#),
        (r#""ordinal":2"#, r#""ordinal":2,"other":false"#),
        (r#""role":"#, r#""id":null,"role":"#),
        (r#""role":"#, r#""id":7,"role":"#),
        (r#""role":"#, r#""id":"","role":"#),
        (r#""role":"#, r#""id":"x/y","role":"#),
        (r#""role":"#, r#""id":"lamp.1:A_b-2","role":"#),
        (r#""role":"#, r#""role":"assistant","role":"#),
        (r#""role":"#, r#""reply_to":"note","role":"#),
        (r#""assistant""#, r#"{"assistant":null}"#),
        ("assistant", "tool"),
        ("message", "tool_call"),
        ("output_text", "input_text"),
        (r#""text":"#, r#""text":"first","text":"#),
        (r#""text":"#, r#""extra":0,"text":"#),
        ("Keep the lantern level.", r#" \t\n\u2003"#),
    ] {
        let row = REPLY.replace(from, to);
        assert_ne!(row, REPLY, "{from}");
        reject(format!("{prefix}{row}\n"), InvalidInput);
    }

    let bad = |row: &Value| reject(format!("{prefix}{row}\n"), InvalidInput);
    let mut row: Value = serde_json::from_str(REPLY).unwrap();
    bad(&json!([
        row["timestamp"],
        2,
        "response_item",
        row["payload"]
    ]));
    let part = row["payload"]["content"][0].clone();
    for content in [
        json!([]),
        json!([part, part]),
        json!([["output_text", "Level"]]),
    ] {
        row["payload"]["content"] = content;
        bad(&row);
    }
    row["payload"] = json!(["message", "b", "assistant", [part]]);
    bad(&row);
}

#[test]
fn options_are_explicit_and_bounded() {
    let input = rollout();
    let long = "p".repeat(97);
    for (origin, revision, project, scope) in [
        ("", 1, "p", "s"),
        ("a_b", 1, "p", "s"),
        ("1234567890123", 1, "p", "s"),
        ("a", 0, "p", "s"),
        ("a", 1, "*", "s"),
        ("a", 1, long.as_str(), "s"),
        ("a", 1, "p", "*"),
        ("a", 1, "p", "a/b"),
    ] {
        let opts = ImportOptions {
            origin: origin.into(),
            revision,
            project: project.into(),
            scope: scope.into(),
            tick: 0,
        };
        assert_eq!(import_rollout(input.as_bytes(), &opts), Err(InvalidOptions));
    }
    let bad = |args: &[&str]| failure(run(args, input.as_bytes()), 2, "invalid_options");
    for flag in (1..IMPORT.len()).step_by(2) {
        let mut args = IMPORT.to_vec();
        args.drain(flag..flag + 2);
        bad(&args);
    }
    for (flag, value) in [
        ("--origin", "hidden.value"),
        ("--revision", "0"),
        ("--revision", "4294967296"),
        ("--tick", "18446744073709551616"),
        ("--scope", "*"),
    ] {
        let mut args = IMPORT.to_vec();
        let index = args.iter().position(|arg| *arg == flag).unwrap();
        args[index + 1] = value;
        bad(&args);
    }
    for extra in ["--unknown", "extra.jsonl", "--project"] {
        let mut args = IMPORT.to_vec();
        args.push(extra);
        bad(&args);
    }
}

#[test]
fn identifiers_and_text_have_distinct_limits() {
    let opts = ImportOptions {
        origin: "A-".repeat(6),
        revision: u32::MAX,
        project: "p".repeat(96),
        scope: "s".repeat(96),
        tick: u64::MAX,
    };
    let id = "b".repeat(94);
    let input = rollout().replace("lamp.1:A_b-2", &id);
    let imported = import_rollout(input.as_bytes(), &opts).unwrap();
    Snapshot::default().apply(&imported.records).unwrap();
    assert_eq!(imported.locations[0].message_id, Some(id));
    reject(
        rollout().replace("lamp.1:A_b-2", &"b".repeat(95)),
        InvalidInput,
    );

    let escaped = r"\u00b0".repeat(4096);
    let input = rollout().replace("Keep the lantern level.", &escaped);
    let imported = import(input).unwrap();
    let Record::Event { event } = &imported.records[1] else {
        panic!("expected a note")
    };
    assert_eq!(event.text, "°".repeat(4096));
    reject(
        rollout().replace("Keep the lantern level.", &(escaped + "x")),
        Limit,
    );
}

fn batch(lines: usize, width: usize) -> String {
    let mut input = String::new();
    for ordinal in 0..lines {
        let row = if ordinal == 0 {
            HEADER.to_owned()
        } else {
            REPLY.replace(r#""ordinal":2"#, &format!(r#""ordinal":{ordinal}"#))
        };
        input.push_str(&row);
        let padding = width.saturating_sub(row.len() + 1);
        input.extend(std::iter::repeat_n(' ', padding));
        input.push('\n');
    }
    input
}

#[test]
fn byte_and_line_limits_include_the_header_and_each_lf() {
    for (lines, width) in [(2, 65_536), (32, 32_768), (2048, 0)] {
        let mut input = batch(lines, width);
        let imported = import(&input).unwrap();
        assert_eq!(imported.records.len(), lines - 1);
        assert_eq!(success(IMPORT, input.as_bytes()), jsonl(&imported.records));
        if width == 0 {
            input = batch(lines + 1, 0);
        } else {
            assert_eq!(input.len(), lines * width);
            input.insert(input.len() - 1, ' ');
        }
        reject(input, Limit);
    }
}

mod unified_and_bind_tests {
    use super::*;
    use oxi_agent_sessions::codex::{
        MAX_FILE_BYTES, RolloutProfile, StructuralLink, compose_structural_records,
        import_rollout_with_profile,
    };
    use oxi_agent_sessions::{Anchor, Mode, Request};
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    const IMPORT_UNIFIED: &[&str] = &[
        "import-codex",
        "--origin",
        "Bay-7",
        "--revision",
        "23",
        "--project",
        "harbor",
        "--scope",
        "pier",
        "--tick",
        "42",
        "--profile",
        "unified",
    ];
    const BIND: &[&str] = &["bind-codex"];

    const S1_HEADER: &str = r#"{"timestamp":"2025-04-01T09:30:00Z","type":"session_meta","payload":{"id":"d2b4147e-4aef-4359-8fff-21dd3e95ded2","session_id":"d2b4147e-4aef-4359-8fff-21dd3e95ded2","cwd":"/gallery"}}"#;
    const S1_USER: &str = r#"{"timestamp":"2025-04-01T09:30:01Z","type":"response_item","payload":{"type":"message","id":"exhibit-7","role":"user","content":[{"type":"input_text","text":"Move the sundial."}]}}"#;

    const S3_HEADER: &str = concat!(
        r#"{"timestamp":"2026-06-15T10:00:00Z","type":"session_meta","payload":{"#,
        r#""id":"9a3f7c12-5b84-4e61-a210-1c8e4d7b2f90","session_id":"9a3f7c12-5b84-4e61-a210-1c8e4d7b2f90","#,
        r#""timestamp":"2026-06-15T09:59:58.250Z","cwd":"/studio/kiln","originator":"cli","#,
        r#""git_branch":"main","git":{"commit":"abcdef0","dirty":false}}}"#,
    );
    const S3_TURN: &str = r#"{"timestamp":"2026-06-15T10:00:01Z","type":"turn_context","payload":{"cwd":"/studio/kiln","approval_policy":"never"}}"#;
    const S3_DEV: &str = r#"{"timestamp":"2026-06-15T10:00:02.100Z","type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"Developer setup prompt."}]}}"#;
    const S3_Q: &str = concat!(
        r#"{"timestamp":"2026-06-15T10:00:03.500Z","type":"response_item","payload":{"#,
        r#""type":"message","id":"q-1","role":"user","content":["#,
        r#"{"type":"input_text","text":"Which glaze finish should we fire?"},"#,
        r#"{"type":"input_text","text":"Need kiln choice today."}]}}"#,
    );
    const S3_REASONING: &str = r#"{"timestamp":"2026-06-15T10:00:04Z","type":"response_item","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"comparing glazes"}]}}"#;
    const S3_CALL: &str = r#"{"timestamp":"2026-06-15T10:00:05Z","type":"response_item","payload":{"type":"function_call","name":"lookup","arguments":"{}","call_id":"call_1"}}"#;
    const S3_CALL_OUT: &str = r#"{"timestamp":"2026-06-15T10:00:06Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_1","output":"cobalt, ochre"}}"#;
    const S3_R1: &str = r#"{"timestamp":"2026-06-15T10:00:07Z","type":"response_item","payload":{"type":"message","id":"r-1","role":"user","content":[{"type":"input_text","text":"Use matte cobalt."}]}}"#;
    const S3_EVENT: &str = r#"{"timestamp":"2026-06-15T10:00:08.001Z","type":"event_msg","payload":{"type":"token_count","total":99}}"#;
    const S3_R2: &str = r#"{"timestamp":"2026-06-15T10:00:09.250Z","type":"response_item","payload":{"type":"message","id":"r-2","role":"user","content":[{"type":"input_text","text":"Switch to satin ochre instead."}]}}"#;

    fn sha256_hex(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(64);
        for b in Sha256::digest(bytes) {
            write!(out, "{b:02x}").unwrap();
        }
        out
    }

    fn s3_rollout() -> String {
        format!(
            "{S3_HEADER}\n{S3_TURN}\n{S3_DEV}\n{S3_Q}\n{S3_REASONING}\n{S3_CALL}\n{S3_CALL_OUT}\n{S3_R1}\n{S3_EVENT}\n{S3_R2}\n"
        )
    }

    fn import_unified(input: impl AsRef<[u8]>) -> Result<Imported, ImportError> {
        import_rollout_with_profile(input.as_ref(), &options(), RolloutProfile::Unified)
    }

    #[track_caller]
    fn reject_unified(input: impl AsRef<[u8]>, error: ImportError) {
        let bytes = input.as_ref();
        assert_eq!(import_unified(bytes), Err(error));
        let name = match error {
            InvalidInput => "invalid_input",
            InvalidOptions => "invalid_options",
            Limit => "limit",
        };
        failure(run(IMPORT_UNIFIED, bytes), 2, name);
    }

    #[test]
    fn unified_import_accepts_s1_s2_and_s3_while_strict_remains_default() {
        // S1: rejected by strict default, accepted by --profile unified.
        let s1 = format!("{S1_HEADER}\n{S1_USER}\n");
        reject(&s1, InvalidInput);
        let imported_s1 = import_unified(&s1).unwrap();
        assert_eq!(imported_s1.records.len(), 1);
        assert_eq!(imported_s1.locations[0].line, 2);
        assert_eq!(
            success(IMPORT_UNIFIED, s1.as_bytes()),
            jsonl(&imported_s1.records)
        );

        // S2: accepted by both strict (default and explicit --profile strict) and unified.
        let s2 = rollout();
        let strict_res = import(&s2).unwrap();
        let unified_res = import_unified(&s2).unwrap();
        assert_eq!(strict_res, unified_res);
        let mut import_strict = IMPORT.to_vec();
        import_strict.extend(["--profile", "strict"]);
        assert_eq!(
            success(&import_strict, s2.as_bytes()),
            jsonl(&strict_res.records)
        );
        assert_eq!(
            success(IMPORT_UNIFIED, s2.as_bytes()),
            jsonl(&unified_res.records)
        );

        // S3: rejected by strict, accepted by unified; skips non-message rows, joins multi-part with LF.
        let s3 = s3_rollout();
        reject(&s3, InvalidInput);
        let imported_s3 = import_unified(&s3).unwrap();
        assert_eq!(imported_s3.records.len(), 3);
        assert_eq!(
            imported_s3
                .locations
                .iter()
                .map(|l| l.line)
                .collect::<Vec<_>>(),
            vec![4, 8, 10]
        );
        let Record::Event { event } = &imported_s3.records[0] else {
            panic!("expected event");
        };
        assert_eq!(
            event.text,
            "Which glaze finish should we fire?\nNeed kiln choice today."
        );
        assert_eq!(event.kind, Kind::Note);
        assert_eq!(event.reply_to, None);
        assert_eq!(
            success(IMPORT_UNIFIED, s3.as_bytes()),
            jsonl(&imported_s3.records)
        );

        // Invalid --profile value fails closed as invalid_options.
        let mut bad_args = IMPORT.to_vec();
        bad_args.extend(["--profile", "unknown"]);
        failure(run(&bad_args, s2.as_bytes()), 2, "invalid_options");
    }

    #[test]
    fn unified_enforces_exact_s4_limits_for_lines_file_line_and_text() {
        // 2048 lines OK (including skipped rows), 2049 lines Limit.
        let mut lines_2048 = format!("{S3_HEADER}\n{S3_TURN}\n{S3_DEV}\n{S3_Q}\n");
        for _ in 4..2048 {
            lines_2048.push_str(S3_EVENT);
            lines_2048.push('\n');
        }
        assert_eq!(lines_2048.lines().count(), 2048);
        let ok_2048 = import_unified(&lines_2048).unwrap();
        assert_eq!(ok_2048.records.len(), 1);
        assert_eq!(
            success(IMPORT_UNIFIED, lines_2048.as_bytes()),
            jsonl(&ok_2048.records)
        );
        let lines_2049 = format!("{lines_2048}{S3_EVENT}\n");
        assert_eq!(lines_2049.lines().count(), 2049);
        reject_unified(lines_2049, Limit);

        // 65536 B line OK / 65537 B line Limit.
        let pad_line = |row: &str, width: usize| -> String {
            let mut s = row.to_owned();
            let pad = width - row.len() - 1;
            s.extend(std::iter::repeat_n(' ', pad));
            s.push('\n');
            assert_eq!(s.len(), width);
            s
        };
        let line_65536 = format!("{S3_HEADER}\n{}", pad_line(S3_R1, 65_536));
        assert!(import_unified(&line_65536).is_ok());
        let line_65537 = format!("{S3_HEADER}\n{}", pad_line(S3_R1, 65_537));
        reject_unified(line_65537, Limit);

        // 1_048_576 B file OK / 1_048_577 B file Limit.
        let mut file_1m = pad_line(S3_HEADER, 32_768);
        file_1m.push_str(&pad_line(S3_R1, 32_768));
        for _ in 2..32 {
            file_1m.push_str(&pad_line(S3_EVENT, 32_768));
        }
        assert_eq!(file_1m.len(), MAX_FILE_BYTES);
        assert!(import_unified(&file_1m).is_ok());
        let mut file_over = file_1m;
        file_over.insert(file_over.len() - 1, ' ');
        assert_eq!(file_over.len(), MAX_FILE_BYTES + 1);
        reject_unified(file_over, Limit);

        // 8192 B text OK / 8193 B text Limit (single-part and multi-part joined with '\n').
        let text_8192 = "a".repeat(8192);
        let single_ok = format!(
            "{S3_HEADER}\n{}\n",
            S3_R1.replace("Use matte cobalt.", &text_8192)
        );
        assert!(import_unified(&single_ok).is_ok());
        let single_over = format!(
            "{S3_HEADER}\n{}\n",
            S3_R1.replace("Use matte cobalt.", &format!("{text_8192}x"))
        );
        reject_unified(single_over, Limit);

        let p1 = "a".repeat(4096);
        let p2_ok = "b".repeat(4095); // 4096 + 1 ('\n') + 4095 == 8192
        let multi_ok = format!(
            "{S3_HEADER}\n{}\n",
            S3_Q.replace("Which glaze finish should we fire?", &p1)
                .replace("Need kiln choice today.", &p2_ok)
        );
        assert!(import_unified(&multi_ok).is_ok());
        let p2_over = "b".repeat(4096); // 4096 + 1 + 4096 == 8193
        let multi_over = format!(
            "{S3_HEADER}\n{}\n",
            S3_Q.replace("Which glaze finish should we fire?", &p1)
                .replace("Need kiln choice today.", &p2_over)
        );
        reject_unified(multi_over, Limit);
    }

    #[test]
    fn unified_rejects_s5_tamper_negatives_atomically_with_empty_stdout() {
        let s3 = s3_rollout();
        // Framing & UTF-8 negatives.
        reject_unified("", InvalidInput);
        reject_unified(s3.trim_end(), InvalidInput);
        reject_unified(s3.replace('\n', "\r\n"), InvalidInput);
        reject_unified(format!("{s3}\n"), InvalidInput);
        let mut bad_utf8 = s3.clone().into_bytes();
        let idx = bad_utf8.len() - 12;
        bad_utf8[idx] = 0xff;
        reject_unified(bad_utf8, InvalidInput);

        // Only skipped rows (zero user/assistant messages) must fail closed.
        let skipped_only =
            format!("{S3_HEADER}\n{S3_TURN}\n{S3_DEV}\n{S3_REASONING}\n{S3_EVENT}\n");
        reject_unified(skipped_only, InvalidInput);

        // Duplicate keys in extra header & skipped rows, bad dates, mismatched session_id, unknown types/roles.
        for (before, after) in [
            (
                r#""git_branch":"main""#,
                r#""git_branch":"main","git_branch":"dev""#,
            ),
            (r#""dirty":false"#, r#""dirty":false,"d\u0069rty":true"#),
            (
                r#""approval_policy":"never""#,
                r#""approval_policy":"never","approval_policy":"always""#,
            ),
            (r#""total":99"#, r#""total":99,"t\u006ftal":100"#),
            (
                r#""call_id":"call_1""#,
                r#""call_id":"call_1","call_id":"call_2""#,
            ),
            (
                r#""output":"cobalt, ochre""#,
                r#""output":"cobalt, ochre","output":"other""#,
            ),
            (r#""summary_text""#, r#""summary_text","type":"dup""#),
            (
                r#""Developer setup prompt.""#,
                r#""Developer setup prompt.","text":"dup""#,
            ),
            ("9a3f7c12", "9A3F7C12"),
            (r#""session_id":"9a3f7c12"#, r#""session_id":"8a3f7c12"#),
            (r#""cwd":"/studio/kiln""#, r#""cwd":"studio/kiln""#),
            ("2026-06-15T09:59:58.250Z", "2025-02-29T00:00:00Z"),
            ("2026-06-15T10:00:07Z", "2026-06-15T24:00:00Z"),
            ("2026-06-15T10:00:07Z", "2026-06-15T10:00:07+00:00"),
            (r#""type":"event_msg""#, r#""type":"custom_event""#),
            (r#""type":"reasoning""#, r#""type":"tool_call""#),
            (r#""role":"developer""#, r#""role":"system""#),
            (r#""id":"r-2""#, r#""id":null"#),
            (r#""id":"r-2""#, r#""id":"r-1""#),
            (
                r#""role":"user","content":[{"type":"input_text","text":"Switch"#,
                r#""role":"user","reply_to":"q-1","content":[{"type":"input_text","text":"Switch"#,
            ),
            (
                r#"{"type":"input_text","text":"Switch to satin ochre instead."}"#,
                r#"{"type":"output_text","text":"Switch to satin ochre instead."}"#,
            ),
            (
                r#"{"type":"input_text","text":"Switch to satin ochre instead."}"#,
                r#"{"type":"input_text","text":"Switch to satin ochre instead.","extra":1}"#,
            ),
            (
                r#"{"type":"input_text","text":"Switch to satin ochre instead."}"#,
                r#"{"type":"input_text","text":"   \t\n"}"#,
            ),
        ] {
            let damaged = s3.replacen(before, after, 1);
            assert_ne!(damaged, s3, "{before}");
            reject_unified(damaged, InvalidInput);
        }

        // Ordinal consistency: header with ordinal requires sequential ordinals across skipped rows.
        let header_ord = S3_HEADER.replacen(
            r#""type":"session_meta""#,
            r#""ordinal":0,"type":"session_meta""#,
            1,
        );
        let turn_ord = S3_TURN.replacen(
            r#""type":"turn_context""#,
            r#""ordinal":1,"type":"turn_context""#,
            1,
        );
        let r1_ord2 = S3_R1.replacen(
            r#""type":"response_item""#,
            r#""ordinal":2,"type":"response_item""#,
            1,
        );
        let r1_ord1 = S3_R1.replacen(
            r#""type":"response_item""#,
            r#""ordinal":1,"type":"response_item""#,
            1,
        );
        assert!(import_unified(format!("{header_ord}\n{turn_ord}\n{r1_ord2}\n")).is_ok());
        // Missing ordinal on body when header had ordinal -> rejected.
        reject_unified(
            format!("{header_ord}\n{S3_TURN}\n{r1_ord2}\n"),
            InvalidInput,
        );
        // Non-sequential ordinal (skipping turn_context ordinal) -> rejected.
        reject_unified(
            format!("{header_ord}\n{turn_ord}\n{r1_ord1}\n"),
            InvalidInput,
        );
        // Ordinal on body when header omitted ordinal -> rejected.
        reject_unified(format!("{S3_HEADER}\n{turn_ord}\n{S3_R1}\n"), InvalidInput);
        // Duplicate escaped ordinal on a skipped row -> rejected.
        let turn_dup_ord = S3_TURN.replacen(
            r#""type":"turn_context""#,
            r#""ordinal":1,"\u006frdinal":1,"type":"turn_context""#,
            1,
        );
        reject_unified(
            format!("{header_ord}\n{turn_dup_ord}\n{r1_ord2}\n"),
            InvalidInput,
        );
        // Message ID length limit in unified import: 94 OK / 95 InvalidInput.
        let id_94 = "q".repeat(94);
        let ok_id = format!("{S3_HEADER}\n{}\n", S3_R1.replace("r-1", &id_94));
        assert!(import_unified(&ok_id).is_ok());
        let bad_id = format!("{S3_HEADER}\n{}\n", S3_R1.replace("r-1", &"q".repeat(95)));
        reject_unified(bad_id, InvalidInput);
        // Non-u64 ordinal (`0.0`, `-0`, `null`) -> rejected.
        for bad_ord in ["0.0", "-0", "null", "1"] {
            let h = S3_HEADER.replacen(
                r#""type":"session_meta""#,
                &format!(r#""ordinal":{bad_ord},"type":"session_meta""#),
                1,
            );
            reject_unified(format!("{h}\n{r1_ord1}\n"), InvalidInput);
        }
    }

    fn bind_input(header: &Value, rollout: &[u8]) -> Vec<u8> {
        let mut out = header.to_string().into_bytes();
        out.push(b'\n');
        out.extend_from_slice(rollout);
        out
    }

    #[test]
    fn bind_codex_links_question_reply_supersedes_without_self_authentication() {
        let s3 = s3_rollout();
        let file_sha = sha256_hex(s3.as_bytes());
        let q_text = "Which glaze finish should we fire?\nNeed kiln choice today.";
        let r1_text = "Use matte cobalt.";
        let r2_text = "Switch to satin ochre instead.";

        let header = json!({
            "schema": 1,
            "profile": "unified",
            "origin": "Bay-7",
            "revision": 23,
            "project": "harbor",
            "scope": "pier",
            "tick": 42,
            "file_sha256": file_sha,
            "links": [
                {
                    "line": 4,
                    "content_sha256": sha256_hex(q_text.as_bytes()),
                    "kind": "question"
                },
                {
                    "line": 8,
                    "content_sha256": sha256_hex(r1_text.as_bytes()),
                    "kind": "reply",
                    "reply_to_line": 4
                },
                {
                    "line": 10,
                    "content_sha256": sha256_hex(r2_text.as_bytes()),
                    "kind": "reply",
                    "reply_to_line": 4,
                    "supersedes_line": 8,
                    "cites_lines": [4]
                }
            ]
        });

        let bound_bytes = success(BIND, &bind_input(&header, s3.as_bytes()));
        let bound_records: Vec<Record> = std::str::from_utf8(&bound_bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(bound_records.len(), 3);
        // Zero Record::Witness or Record::Withdraw emitted!
        assert!(
            bound_records
                .iter()
                .all(|record| matches!(record, Record::Event { .. }))
        );

        // Library compose_structural_records matches CLI output byte-for-byte.
        let imported = import_unified(&s3).unwrap();
        let lib_links: Vec<StructuralLink> =
            serde_json::from_value(header["links"].clone()).unwrap();
        let composed = compose_structural_records(&imported, &file_sha, &lib_links).unwrap();
        assert_eq!(bound_records, composed);
        assert_eq!(bound_bytes, jsonl(&composed));

        // Pipe bind-codex output into `trace`: follows Question -> Reply -> supersedes (NO missing_question),
        // yet MUST stay Status::Unknown, current=None, gap=Some("no_direct_reply"),
        // with Actor::Unknown, Delivery::Unknown, witnessed_at=None on EVERY citation!
        let trace_args = [
            "trace",
            "--project=harbor",
            "--scope=pier",
            "--query=glaze finish",
        ];
        let traced: Response = serde_json::from_slice(&success(&trace_args, &bound_bytes)).unwrap();
        assert!(traced.complete);
        assert_eq!(traced.evidence.len(), 3);
        assert_eq!(traced.status, Status::Unknown);
        assert_eq!(traced.current, None);
        assert_eq!(traced.gap.as_deref(), Some("no_direct_reply"));
        assert_ne!(traced.gap.as_deref(), Some("missing_question"));
        for citation in &traced.evidence {
            assert_eq!(citation.actor, Actor::Unknown);
            assert_eq!(citation.delivery, Delivery::Unknown);
            assert_eq!(citation.witnessed_at, None);
        }

        // Verify the structural links point to the deterministic imported Event IDs.
        let q_id = format!("c:Bay-7:23:{file_sha}:4");
        let r1_id = format!("c:Bay-7:23:{file_sha}:8");
        let r2_id = format!("c:Bay-7:23:{file_sha}:10");
        let ev_r2 = traced
            .evidence
            .iter()
            .find(|c| c.event.id == r2_id)
            .unwrap();
        assert_eq!(ev_r2.event.kind, Kind::Reply);
        assert_eq!(ev_r2.event.reply_to.as_deref(), Some(q_id.as_str()));
        assert_eq!(ev_r2.event.supersedes.as_deref(), Some(r1_id.as_str()));
        assert_eq!(ev_r2.event.cites, vec![q_id]);

        // Separately composing independent external Record::Witness records into Snapshot::apply()
        // on top of bind-codex output resolves Status::Supported cleanly!
        let mut snapshot = Snapshot::default();
        snapshot.apply(&bound_records).unwrap();
        snapshot
            .apply(&[
                Record::Witness {
                    id: r1_id,
                    actor: Actor::Owner,
                    delivery: Delivery::Direct,
                    seen: 42,
                },
                Record::Witness {
                    id: r2_id.clone(),
                    actor: Actor::Owner,
                    delivery: Delivery::Direct,
                    seen: 42,
                },
            ])
            .unwrap();
        let supported = snapshot
            .query(&Request {
                mode: Mode::Trace,
                anchor: Anchor::Text("glaze finish".into()),
                project: "harbor".into(),
                scope: "pier".into(),
                valid_at: u64::MAX,
                known_at: u64::MAX,
                max_reads: 6,
                max_bytes: 8192,
                expected_generation: None,
            })
            .unwrap();
        assert!(supported.complete);
        assert_eq!(supported.status, Status::Supported);
        assert_eq!(supported.current.as_deref(), Some(r2_id.as_str()));
        assert_eq!(supported.gap, None);
    }

    #[test]
    fn bind_codex_rejects_authority_fields_tampered_digests_and_invalid_links() {
        let s3 = s3_rollout();
        let file_sha = sha256_hex(s3.as_bytes());
        let q_sha = sha256_hex(b"Which glaze finish should we fire?\nNeed kiln choice today.");
        let r1_sha = sha256_hex(b"Use matte cobalt.");
        let base_header = json!({
            "schema": 1,
            "profile": "unified",
            "origin": "Bay-7",
            "revision": 23,
            "project": "harbor",
            "scope": "pier",
            "tick": 42,
            "file_sha256": file_sha,
            "links": [
                {"line": 4, "content_sha256": q_sha, "kind": "question"},
                {"line": 8, "content_sha256": r1_sha, "kind": "reply", "reply_to_line": 4}
            ]
        });

        // Passing witness, actor, delivery, or witnessed_at anywhere in header or links fails closed!
        for forbidden in ["witness", "actor", "delivery", "witnessed_at"] {
            let mut top = base_header.clone();
            top[forbidden] = json!("owner");
            failure(
                run(BIND, &bind_input(&top, s3.as_bytes())),
                2,
                "invalid_input",
            );

            let mut nested = base_header.clone();
            nested["links"][0][forbidden] = json!("direct");
            failure(
                run(BIND, &bind_input(&nested, s3.as_bytes())),
                2,
                "invalid_input",
            );
        }

        // Reject positional StructuralLink arrays (truncated and full) and externally-tagged kind
        // both directly via serde_json and inside bind-codex links.
        for bad_link in [
            json!([4, q_sha, "question"]),
            json!([4, q_sha, "question", null, [], null, null]),
            json!({"line": 4, "content_sha256": q_sha, "kind": {"question": null}}),
        ] {
            assert!(
                serde_json::from_str::<StructuralLink>(&bad_link.to_string()).is_err(),
                "{bad_link}"
            );
            let mut h = base_header.clone();
            h["links"] = json!([bad_link]);
            failure(
                run(BIND, &bind_input(&h, s3.as_bytes())),
                2,
                "invalid_input",
            );
        }

        // Reject explicit null profile, bad schema, duplicate keys, extra CLI args, and >16KiB header.
        for bad_hdr in [
            {
                let mut h = base_header.clone();
                h["profile"] = Value::Null;
                h.to_string()
            },
            {
                let mut h = base_header.clone();
                h["profile"] = json!({"unified": null});
                h.to_string()
            },
            {
                let mut h = base_header.clone();
                h["schema"] = json!(2);
                h.to_string()
            },
            base_header
                .to_string()
                .replace(r#""schema":1"#, r#""schema":1,"schema":1"#),
            base_header
                .to_string()
                .replace(r#""line":4"#, r#""line":4,"\u006cine":4"#),
            format!("{base_header}\r"),
            json!([
                1,
                "unified",
                "Bay-7",
                23,
                "harbor",
                "pier",
                42,
                file_sha,
                []
            ])
            .to_string(),
        ] {
            let payload = [bad_hdr.as_bytes(), b"\n", s3.as_bytes()].concat();
            failure(run(BIND, &payload), 2, "invalid_input");
        }
        // Reject non-UTF-8 bytes in bind-codex header line.
        let bad_utf8_hdr = [b"{\"x\":\"\xff\"}\n".as_slice(), s3.as_bytes()].concat();
        failure(run(BIND, &bad_utf8_hdr), 2, "invalid_input");
        // Header exact 16 KiB boundary succeeds; 16 KiB + 1 fails as limit.
        let base_str = base_header.to_string();
        let padded = format!("{base_str:<16384}");
        assert_eq!(padded.len(), 16_384);
        let ok_padded = [padded.as_bytes(), b"\n", s3.as_bytes()].concat();
        assert!(!success(BIND, &ok_padded).is_empty());
        let over_padded = [padded.as_bytes(), b" \n", s3.as_bytes()].concat();
        failure(run(BIND, &over_padded), 2, "limit");

        // Positive check for `corrects_line` structural link.
        let mut with_corrects = base_header.clone();
        with_corrects["links"] = json!([
            {"line": 4, "content_sha256": q_sha, "kind": "question"},
            {"line": 8, "content_sha256": r1_sha, "kind": "reply", "reply_to_line": 4},
            {
                "line": 10,
                "content_sha256": sha256_hex(b"Switch to satin ochre instead."),
                "kind": "reply",
                "reply_to_line": 4,
                "corrects_line": 8
            }
        ]);
        let corr_bytes = success(BIND, &bind_input(&with_corrects, s3.as_bytes()));
        let corr_records: Vec<Record> = std::str::from_utf8(&corr_bytes)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let Record::Event { event } = &corr_records[2] else {
            panic!("expected event");
        };
        assert_eq!(
            event.corrects.as_deref(),
            Some(format!("c:Bay-7:23:{file_sha}:8").as_str())
        );

        // Extra CLI args to bind-codex fail closed as invalid_options.
        for args in [
            &["bind-codex", "--help"][..],
            &["bind-codex", "--extra"][..],
            &["bind-codex", "file.jsonl"][..],
            &["bind-codex", "--"][..],
        ] {
            failure(run(args, b""), 2, "invalid_options");
        }

        // Invalid options inside header fail closed as invalid_options.
        let mut bad_origin = base_header.clone();
        bad_origin["origin"] = json!("bad.origin");
        failure(
            run(BIND, &bind_input(&bad_origin, s3.as_bytes())),
            2,
            "invalid_options",
        );

        // Tampered file_sha256, uppercase file_sha256, tampered content_sha256,
        // non-message/skipped target line, duplicate link line, self-link, >16 cites all fail closed!
        let imported = import_unified(&s3).unwrap();
        let bad_cases = [
            // Tampered file_sha256
            {
                let mut h = base_header.clone();
                h["file_sha256"] = json!("0".repeat(64));
                h
            },
            // Uppercase file_sha256
            {
                let mut h = base_header.clone();
                h["file_sha256"] = json!(file_sha.to_uppercase());
                h
            },
            // Tampered content_sha256
            {
                let mut h = base_header.clone();
                h["links"][0]["content_sha256"] = json!("f".repeat(64));
                h
            },
            // Uppercase content_sha256
            {
                let mut h = base_header.clone();
                h["links"][0]["content_sha256"] = json!(q_sha.to_uppercase());
                h
            },
            // Non-message line (header line 1)
            {
                let mut h = base_header.clone();
                h["links"][0]["line"] = json!(1);
                h
            },
            // Skipped line (line 3 developer message)
            {
                let mut h = base_header.clone();
                h["links"][0]["line"] = json!(3);
                h
            },
            // Invalid target line (line 2 turn_context)
            {
                let mut h = base_header.clone();
                h["links"][1]["reply_to_line"] = json!(2);
                h
            },
            // Invalid target line in cites_lines (line 5 reasoning)
            {
                let mut h = base_header.clone();
                h["links"][1]["cites_lines"] = json!([5]);
                h
            },
            // Duplicate link line
            {
                let mut h = base_header.clone();
                h["links"] = json!([
                    {"line": 4, "content_sha256": q_sha, "kind": "question"},
                    {"line": 4, "content_sha256": q_sha, "kind": "note"}
                ]);
                h
            },
            // Self-link on reply_to_line
            {
                let mut h = base_header.clone();
                h["links"][1]["reply_to_line"] = json!(8);
                h
            },
            // Self-link on cites_lines
            {
                let mut h = base_header.clone();
                h["links"][1]["cites_lines"] = json!([8]);
                h
            },
            // Self-link on corrects_line
            {
                let mut h = base_header.clone();
                h["links"][1]["corrects_line"] = json!(8);
                h
            },
            // Self-link on supersedes_line
            {
                let mut h = base_header.clone();
                h["links"][1]["supersedes_line"] = json!(8);
                h
            },
            // Duplicate cites_lines entry
            {
                let mut h = base_header.clone();
                h["links"][1]["cites_lines"] = json!([4, 4]);
                h
            },
            // Too many cites (> 16)
            {
                let mut h = base_header.clone();
                h["links"][1]["cites_lines"] = json!(vec![4usize; 17]);
                h
            },
        ];

        for bad in bad_cases {
            failure(
                run(BIND, &bind_input(&bad, s3.as_bytes())),
                2,
                "invalid_input",
            );
            let links: Vec<StructuralLink> = serde_json::from_value(bad["links"].clone()).unwrap();
            assert_eq!(
                compose_structural_records(&imported, bad["file_sha256"].as_str().unwrap(), &links),
                Err(InvalidInput)
            );
        }

        // Strict profile is default when "profile" is omitted from bind-codex header:
        // rejects S3, accepts S2.
        let mut s3_no_profile = base_header.clone();
        s3_no_profile.as_object_mut().unwrap().remove("profile");
        failure(
            run(BIND, &bind_input(&s3_no_profile, s3.as_bytes())),
            2,
            "invalid_input",
        );

        let s2 = rollout();
        let s2_header = json!({
            "schema": 1,
            "origin": "Bay-7",
            "revision": 23,
            "project": "harbor",
            "scope": "pier",
            "tick": 42,
            "file_sha256": SHA,
            "links": [
                {
                    "line": 2,
                    "content_sha256": sha256_hex("  Tilt the lantern 7°?\n\"Amber\" ★  ".as_bytes()),
                    "kind": "question"
                },
                {
                    "line": 3,
                    "content_sha256": sha256_hex(b"Keep the lantern level."),
                    "kind": "reply",
                    "reply_to_line": 2
                }
            ]
        });
        let s2_bound = success(BIND, &bind_input(&s2_header, s2.as_bytes()));
        let s2_traced = query("trace", &s2_bound);
        assert_eq!(s2_traced.status, Status::Unknown);
        assert_eq!(s2_traced.gap.as_deref(), Some("no_direct_reply"));
        assert_eq!(s2_traced.evidence.len(), 2);

        // Closed stdout pipe on bind-codex reports exit 3 `io`.
        #[cfg(unix)]
        {
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let out = run_with_stdout(BIND, &bind_input(&s2_header, s2.as_bytes()), writer.into());
            failure(out, 3, "io");
        }
    }

    #[test]
    fn import_and_bind_telemetry_reconcile_counts_outcomes_and_byte_exactness() {
        use oxi_agent_sessions::codex::{
            BindTelemetry, ImportOutcome, ImportTelemetry, SkippedRowCounts,
            compose_structural_records_with_telemetry, import_rollout_with_telemetry,
        };

        // 1 header + 11 skipped rows (distinct count per kind) + 3 messages = 15 lines.
        let file = format!(
            "{S3_HEADER}\n{S3_TURN}\n{S3_TURN}\n{S3_EVENT}\n{S3_CALL}\n{S3_CALL}\n{S3_CALL}\n\
             {S3_CALL_OUT}\n{S3_CALL_OUT}\n{S3_REASONING}\n{S3_DEV}\n{S3_DEV}\n{S3_Q}\n{S3_R1}\n{S3_R2}\n"
        );
        let bytes = file.as_bytes();
        let expected_skipped = SkippedRowCounts {
            turn_context: 2,
            event_msg: 1,
            function_call: 3,
            function_call_output: 2,
            reasoning: 1,
            developer_message: 2,
        };
        let opts = options();

        // 1. Library import_rollout_with_telemetry (Unified Ok + Strict Ok + all error outcomes).
        let (imp_res, imp_tel) =
            import_rollout_with_telemetry(bytes, &opts, RolloutProfile::Unified);
        let imported = imp_res.unwrap();
        assert_eq!(
            imported,
            import_rollout_with_profile(bytes, &opts, RolloutProfile::Unified).unwrap()
        );
        assert_eq!(
            imp_tel,
            ImportTelemetry {
                schema: 1,
                profile: RolloutProfile::Unified,
                total_lines: 15,
                file_bytes: bytes.len(),
                messages_emitted: 3,
                rows_skipped_non_message: 11,
                rows_skipped_by_kind: expected_skipped,
                outcome: ImportOutcome::Ok,
            }
        );

        let s2 = rollout();
        let (s2_res, s2_tel) =
            import_rollout_with_telemetry(s2.as_bytes(), &opts, RolloutProfile::Strict);
        assert!(s2_res.is_ok());
        assert_eq!(
            s2_tel,
            ImportTelemetry {
                schema: 1,
                profile: RolloutProfile::Strict,
                total_lines: 3,
                file_bytes: s2.len(),
                messages_emitted: 2,
                rows_skipped_non_message: 0,
                rows_skipped_by_kind: SkippedRowCounts::default(),
                outcome: ImportOutcome::Ok,
            }
        );

        let mut bad_opts = opts.clone();
        bad_opts.revision = 0;
        let (err_opt, tel_opt) =
            import_rollout_with_telemetry(bytes, &bad_opts, RolloutProfile::Unified);
        assert_eq!(err_opt, Err(InvalidOptions));
        assert_eq!(tel_opt.outcome, ImportOutcome::InvalidOptions);
        assert_eq!(tel_opt.messages_emitted, 0);
        assert_eq!(tel_opt.total_lines, 0);

        let bad_mid = format!("{S3_HEADER}\n{S3_TURN}\nnot-json\n");
        let (err_in, tel_in) =
            import_rollout_with_telemetry(bad_mid.as_bytes(), &opts, RolloutProfile::Unified);
        assert_eq!(err_in, Err(InvalidInput));
        assert_eq!(tel_in.outcome, ImportOutcome::InvalidInput);
        assert_eq!(tel_in.total_lines, 3);
        assert_eq!(tel_in.messages_emitted, 0);
        assert_eq!(tel_in.rows_skipped_by_kind.turn_context, 1);
        assert_eq!(tel_in.rows_skipped_non_message, 1);

        let oversized = vec![b'a'; oxi_agent_sessions::codex::MAX_FILE_BYTES + 1];
        let (err_lim, tel_lim) =
            import_rollout_with_telemetry(&oversized, &opts, RolloutProfile::Unified);
        assert_eq!(err_lim, Err(Limit));
        assert_eq!(tel_lim.outcome, ImportOutcome::Limit);
        assert_eq!(tel_lim.messages_emitted, 0);
        assert_eq!(tel_lim.file_bytes, oversized.len());

        // 2. CLI import-codex byte-exactness + single-line stderr on error with --emit-telemetry.
        let import_base = [IMPORT, &["--profile", "unified"]].concat();
        let import_tel_args = [&import_base[..], &["--emit-telemetry"]].concat();
        let out_without = run(&import_base, bytes);
        let out_with = run(&import_tel_args, bytes);
        assert_eq!(out_without.status.code(), Some(0));
        assert_eq!(out_with.status.code(), Some(0));
        assert!(out_without.stderr.is_empty());
        assert_eq!(out_with.stdout, out_without.stdout);
        let cli_imp_tel: ImportTelemetry = serde_json::from_slice(&out_with.stderr).unwrap();
        assert_eq!(cli_imp_tel, imp_tel);

        // Exit 2 error with --emit-telemetry emits ONLY the existing error JSON line on stderr.
        failure(
            run(&import_tel_args, bad_mid.as_bytes()),
            2,
            "invalid_input",
        );
        failure(run(&import_tel_args, &oversized), 2, "limit");

        // 3. Library compose_structural_records_with_telemetry (0 links, 3 links, InvalidInput).
        let file_sha = sha256_hex(bytes);
        let q_sha = sha256_hex(b"Which glaze finish should we fire?\nNeed kiln choice today.");
        let r1_sha = sha256_hex(b"Use matte cobalt.");
        let r2_sha = sha256_hex(b"Switch to satin ochre instead.");
        let links: Vec<StructuralLink> = serde_json::from_value(json!([
            {"line": 13, "content_sha256": q_sha, "kind": "question"},
            {"line": 14, "content_sha256": r1_sha, "kind": "reply", "reply_to_line": 13},
            {"line": 15, "content_sha256": r2_sha, "kind": "reply", "reply_to_line": 13, "supersedes_line": 14}
        ]))
        .unwrap();

        let (bind_zero_res, bind_zero_tel) =
            compose_structural_records_with_telemetry(&imported, &file_sha, &[], imp_tel);
        assert!(bind_zero_res.is_ok());
        assert_eq!(bind_zero_tel.structural_links_applied, 0);
        assert_eq!(bind_zero_tel.messages_emitted, 3);
        assert_eq!(bind_zero_tel.outcome, ImportOutcome::Ok);

        let (bind_res, bind_tel) =
            compose_structural_records_with_telemetry(&imported, &file_sha, &links, imp_tel);
        assert_eq!(
            bind_res.unwrap(),
            compose_structural_records(&imported, &file_sha, &links).unwrap()
        );
        assert_eq!(
            bind_tel,
            BindTelemetry {
                schema: 1,
                profile: RolloutProfile::Unified,
                total_lines: 15,
                file_bytes: bytes.len(),
                messages_emitted: 3,
                rows_skipped_non_message: 11,
                rows_skipped_by_kind: expected_skipped,
                structural_links_applied: 3,
                outcome: ImportOutcome::Ok,
            }
        );

        let (bind_err, bind_err_tel) =
            compose_structural_records_with_telemetry(&imported, &"0".repeat(64), &links, imp_tel);
        assert_eq!(bind_err, Err(InvalidInput));
        assert_eq!(bind_err_tel.outcome, ImportOutcome::InvalidInput);
        assert_eq!(bind_err_tel.messages_emitted, 0);
        assert_eq!(bind_err_tel.structural_links_applied, 0);

        // 4. CLI bind-codex byte-exactness (omitted, false, true) + clean exit-2 error.
        let base_hdr = json!({
            "schema": 1,
            "profile": "unified",
            "origin": "Bay-7",
            "revision": 23,
            "project": "harbor",
            "scope": "pier",
            "tick": 42,
            "file_sha256": file_sha,
            "links": [
                {"line": 13, "content_sha256": q_sha, "kind": "question"},
                {"line": 14, "content_sha256": r1_sha, "kind": "reply", "reply_to_line": 13},
                {"line": 15, "content_sha256": r2_sha, "kind": "reply", "reply_to_line": 13, "supersedes_line": 14}
            ]
        });
        let mut false_hdr = base_hdr.clone();
        false_hdr["emit_telemetry"] = json!(false);
        let mut true_hdr = base_hdr.clone();
        true_hdr["emit_telemetry"] = json!(true);

        let b_default = run(BIND, &bind_input(&base_hdr, bytes));
        let b_false = run(BIND, &bind_input(&false_hdr, bytes));
        let b_true = run(BIND, &bind_input(&true_hdr, bytes));
        assert_eq!(b_default.status.code(), Some(0));
        assert_eq!(b_false.status.code(), Some(0));
        assert_eq!(b_true.status.code(), Some(0));
        assert!(b_default.stderr.is_empty());
        assert!(b_false.stderr.is_empty());
        assert_eq!(b_default.stdout, b_false.stdout);
        assert_eq!(b_default.stdout, b_true.stdout);
        let cli_bind_tel: BindTelemetry = serde_json::from_slice(&b_true.stderr).unwrap();
        assert_eq!(cli_bind_tel, bind_tel);

        // Exit 2 error with emit_telemetry=true emits ONLY the existing JSON error line on stderr.
        let mut bad_sha_hdr = true_hdr.clone();
        bad_sha_hdr["file_sha256"] = json!("0".repeat(64));
        failure(
            run(BIND, &bind_input(&bad_sha_hdr, bytes)),
            2,
            "invalid_input",
        );

        // Closed stderr pipe on opted-in import-codex and bind-codex exits 3 cleanly.
        #[cfg(unix)]
        {
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let mut child = Command::new(BIN)
                .args(import_tel_args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(writer)
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(bytes).unwrap();
            let out = child.wait_with_output().unwrap();
            assert_eq!(out.status.code(), Some(3));

            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let mut child = Command::new(BIN)
                .args(BIND)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(writer)
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(&bind_input(&true_hdr, bytes))
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert_eq!(out.status.code(), Some(3));
        }
    }

    #[test]
    fn bind_header_rejects_invalid_or_duplicate_emit_telemetry_and_extra_cli_flag() {
        let s3 = s3_rollout();
        let file_sha = sha256_hex(s3.as_bytes());
        let base_hdr = json!({
            "schema": 1,
            "profile": "unified",
            "origin": "Bay-7",
            "revision": 23,
            "project": "harbor",
            "scope": "pier",
            "tick": 42,
            "file_sha256": file_sha,
            "links": []
        });

        for bad_val in [Value::Null, json!("true"), json!(1), json!([]), json!({})] {
            let mut h = base_hdr.clone();
            h["emit_telemetry"] = bad_val;
            failure(
                run(BIND, &bind_input(&h, s3.as_bytes())),
                2,
                "invalid_input",
            );
        }

        let mut with_flag = base_hdr;
        with_flag["emit_telemetry"] = json!(true);
        let raw = with_flag.to_string();
        for dup in [
            raw.replace(
                r#""emit_telemetry":true"#,
                r#""emit_telemetry":true,"emit_telemetry":true"#,
            ),
            raw.replace(
                r#""emit_telemetry":true"#,
                r#""emit_telemetry":true,"\u0065mit_telemetry":false"#,
            ),
        ] {
            let payload = [dup.as_bytes(), b"\n", s3.as_bytes()].concat();
            failure(run(BIND, &payload), 2, "invalid_input");
        }

        // Positional 10-element JSON array (including emit_telemetry slot) is also rejected.
        let pos = json!([
            1,
            "unified",
            true,
            "Bay-7",
            23,
            "harbor",
            "pier",
            42,
            file_sha,
            []
        ]);
        failure(
            run(BIND, &bind_input(&pos, s3.as_bytes())),
            2,
            "invalid_input",
        );

        // Extra CLI argument --emit-telemetry on bind-codex fails closed as invalid_options.
        failure(
            run(&["bind-codex", "--emit-telemetry"], b""),
            2,
            "invalid_options",
        );
    }

    #[test]
    fn compose_structural_records_with_telemetry_validates_import_telemetry_fail_closed() {
        use oxi_agent_sessions::codex::{
            BindTelemetry, ImportOutcome, ImportTelemetry, MAX_FILE_BYTES, SkippedRowCounts,
            compose_structural_records_with_telemetry, import_rollout_with_telemetry,
        };

        let s3 = s3_rollout();
        let bytes = s3.as_bytes();
        let (imported, valid_tel) =
            import_rollout_with_telemetry(bytes, &options(), RolloutProfile::Unified);
        let imported = imported.unwrap();
        let file_sha = sha256_hex(bytes);

        let overflowing_skipped = SkippedRowCounts {
            turn_context: usize::MAX,
            event_msg: 1,
            ..SkippedRowCounts::default()
        };
        assert_eq!(overflowing_skipped.checked_total(), None);
        assert_eq!(
            valid_tel.rows_skipped_by_kind.checked_total(),
            Some(valid_tel.rows_skipped_non_message)
        );

        let invalid_cases = [
            // outcome != Ok
            ImportTelemetry {
                outcome: ImportOutcome::InvalidInput,
                ..valid_tel
            },
            // schema != 1
            ImportTelemetry {
                schema: 2,
                ..valid_tel
            },
            // mismatched messages_emitted
            ImportTelemetry {
                messages_emitted: valid_tel.messages_emitted + 1,
                total_lines: valid_tel.total_lines + 1,
                ..valid_tel
            },
            // mismatched rows_skipped_non_message
            ImportTelemetry {
                rows_skipped_non_message: valid_tel.rows_skipped_non_message + 1,
                ..valid_tel
            },
            // mismatched total_lines
            ImportTelemetry {
                total_lines: valid_tel.total_lines + 1,
                ..valid_tel
            },
            // total_lines > MAX_LINES (2048)
            ImportTelemetry {
                rows_skipped_by_kind: SkippedRowCounts {
                    turn_context: 2046,
                    ..SkippedRowCounts::default()
                },
                rows_skipped_non_message: 2046,
                total_lines: 1 + valid_tel.messages_emitted + 2046,
                ..valid_tel
            },
            // file_bytes == 0
            ImportTelemetry {
                file_bytes: 0,
                ..valid_tel
            },
            // file_bytes > MAX_FILE_BYTES
            ImportTelemetry {
                file_bytes: MAX_FILE_BYTES + 1,
                ..valid_tel
            },
            // Strict profile with non-zero skipped rows
            ImportTelemetry {
                profile: RolloutProfile::Strict,
                ..valid_tel
            },
            // Overflowing SkippedRowCounts (usize::MAX)
            ImportTelemetry {
                rows_skipped_by_kind: overflowing_skipped,
                rows_skipped_non_message: usize::MAX,
                ..valid_tel
            },
        ];

        for bad_tel in invalid_cases {
            let expected = BindTelemetry {
                schema: 1,
                profile: bad_tel.profile,
                total_lines: 0,
                file_bytes: 0,
                messages_emitted: 0,
                rows_skipped_non_message: 0,
                rows_skipped_by_kind: SkippedRowCounts::default(),
                structural_links_applied: 0,
                outcome: ImportOutcome::InvalidInput,
            };
            assert_eq!(
                compose_structural_records_with_telemetry(&imported, &file_sha, &[], bad_tel),
                (Err(InvalidInput), expected),
                "{bad_tel:?}"
            );
        }
    }
}
