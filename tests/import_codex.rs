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
