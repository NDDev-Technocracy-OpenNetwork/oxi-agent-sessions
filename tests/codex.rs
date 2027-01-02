//! The caller supplies the reference independently. Only byte equality is tested.

use oxi_agent_sessions::codex::{Binding, Candidate, Gap, MAX_FILE_BYTES, Offsets, check_bytes};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_oxi-agent-sessions");
const VERIFY: &str = "verify-codex";
const ORIGIN: &str = "press:ochre.7_A-3";
const SESSION: &str = "da7e58d1-46c0-4afe-901d-3e22d855644a";
const MESSAGE: &str = "petal:2.a_B";
const META: &str = r#"{"timestamp":"2024-02-29T06:07:08.009Z","type":"session_meta","payload":{"id":"da7e58d1-46c0-4afe-901d-3e22d855644a","session_id":"da7e58d1-46c0-4afe-901d-3e22d855644a","cwd":"/studio/saffron"}}"#;
const QUESTION: &str = r#"{"timestamp":"2024-02-29T06:07:09Z","type":"response_item","payload":{"type":"message","id":"bud-1","role":"user","content":[{"type":"input_text","text":"iris-雪?"}]}}"#;
const REPLY: &str = r#"{"timestamp":"2024-02-29T06:07:10Z","type":"response_item","payload":{"type":"message","id":"petal:2.a_B","role":"assistant","content":[{"type":"output_text","text":"iris-雪|\uD83C\uDF3F\n\"\\\/\u00e9|iris-雪\t"}]}}"#;
const DECODED: &str = "iris-雪|🌿\n\"\\/é|iris-雪\t";

fn document() -> String {
    format!("{META}\n{QUESTION}\n{REPLY}\n")
}

fn hash(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(64);
    for octet in Sha256::digest(bytes) {
        write!(result, "{octet:02x}").unwrap();
    }
    result
}

fn reference(file: &[u8]) -> Binding {
    Binding {
        origin: ORIGIN.into(),
        revision: 7,
        session: SESSION.into(),
        message: MESSAGE.into(),
        role: "assistant".into(),
        line: 3,
        start: 20,
        end: 28,
        file_sha256: hash(file),
        content_sha256: hash(DECODED.as_bytes()),
        span_sha256: hash("iris-雪".as_bytes()),
    }
}

fn source(bytes: &[u8]) -> Candidate<'_> {
    Candidate {
        origin: ORIGIN,
        revision: 7,
        bytes,
    }
}

// Build the request on the caller side, independent of how Binding is read.
fn header(b: &Binding) -> Value {
    json!({
        "schema": 1,
        "binding": {
            "origin": b.origin, "revision": b.revision, "session": b.session,
            "message": b.message, "role": b.role, "line": b.line,
            "start": b.start, "end": b.end, "file_sha256": b.file_sha256,
            "content_sha256": b.content_sha256, "span_sha256": b.span_sha256
        },
        "candidates": [{"origin": ORIGIN, "revision": 7}]
    })
}

fn spawn(args: &[&str]) -> Child {
    Command::new(BIN)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn run(args: &[&str], input: &[u8]) -> Output {
    let mut child = spawn(args);
    if let Err(error) = child.stdin.take().unwrap().write_all(input) {
        // A rejected header can close the pipe before the body is written.
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }
    child.wait_with_output().unwrap()
}

fn request(first_line: &str, file: &[u8]) -> Output {
    run(&[VERIFY], &[first_line.as_bytes(), b"\n", file].concat())
}

fn check_output(output: &Output, code: i32) {
    assert_eq!(output.status.code(), Some(code));
    for stream in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(stream);
        for marker in [
            ORIGIN,
            SESSION,
            MESSAGE,
            "iris",
            "雪",
            "saffron",
            "bud-1",
            "secret-ink",
        ] {
            assert!(!text.contains(marker), "echoed input marker {marker}");
        }
    }
    if code == 0 || code == 1 {
        assert!(output.stderr.is_empty());
    }
}

fn response(output: Output, code: i32, expected: Value) {
    check_output(&output, code);
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        expected
    );
}

fn unknown(output: Output, reason: &str) {
    response(
        output,
        1,
        json!({"schema":1, "status":"unknown", "reason":reason}),
    );
}

fn matched(b: &Binding, file: &[u8], raw: [usize; 2]) {
    let decoded = [b.start, b.end];
    assert_eq!(
        check_bytes(b, &[source(file)]),
        Ok(Offsets {
            line: b.line,
            decoded,
            raw
        })
    );
    response(
        request(&header(b).to_string(), file),
        0,
        json!({
            "schema":1, "status":"bytes_match", "line":b.line, "decoded":decoded, "raw":raw
        }),
    );
}

#[test]
fn offsets_follow_the_bound_occurrence_across_escapes_and_repeated_text() {
    let file = document();
    let bytes = file.as_bytes();
    // Row starts are 0, 195 and 364. The second reply occurrence has
    // 20 decoded prefix bytes but 36 source bytes after the opening quote.
    for range in [349..357, 530..538, 566..574] {
        assert_eq!(&file[range], "iris-雪");
    }
    let mut b = reference(bytes);
    matched(&b, bytes, [566, 574]);
    b.start = 0;
    b.end = 8;
    matched(&b, bytes, [530, 538]);
    b.message = "bud-1".into();
    b.role = "user".into();
    b.line = 2;
    b.content_sha256 = hash("iris-雪?".as_bytes());
    matched(&b, bytes, [349, 357]);
    let text_first = file.replace(
        r#""type":"input_text","text":"iris-雪?""#,
        r#""text":"iris-雪?","type":"input_text""#,
    );
    b.file_sha256 = hash(text_first.as_bytes());
    matched(&b, text_first.as_bytes(), [329, 337]);

    let shorter = file.replace(r"\uD83C\uDF3F", "🌿").replace(r"\u00e9", "é");
    matched(
        &reference(shorter.as_bytes()),
        shorter.as_bytes(),
        [554, 562],
    );
}

#[test]
fn a_whole_text_span_preserves_the_supplied_unicode_spelling() {
    let text = "e\u{301}";
    let question = QUESTION.replace("iris-雪?", text);
    let file = format!("{META}\n{question}\n");
    let bytes = file.as_bytes();
    let mut b = Binding {
        line: 2,
        message: "bud-1".into(),
        role: "user".into(),
        start: 0,
        end: 3,
        content_sha256: hash(text.as_bytes()),
        span_sha256: hash(text.as_bytes()),
        ..reference(bytes)
    };
    matched(&b, bytes, [349, 352]);
    b.span_sha256 = hash("é".as_bytes());
    assert_eq!(check_bytes(&b, &[source(bytes)]), Err(Gap::Mismatch));
}

#[test]
fn a_decoded_match_cannot_borrow_literal_bytes_from_elsewhere() {
    let escaped = document().replace("|iris-雪", r"|\u0069ris-雪");
    let bytes = escaped.as_bytes();
    let b = reference(bytes);
    assert_eq!(check_bytes(&b, &[source(bytes)]), Err(Gap::NotLiteral));
    unknown(request(&header(&b).to_string(), bytes), "not_literal");

    let file = document();
    let bytes = file.as_bytes();
    for (start, end) in [
        (9, 13),
        (13, 14),
        (14, 15),
        (15, 16),
        (16, 17),
        (17, 19),
        (8, 20),
        (20, 29),
    ] {
        let b = Binding {
            start,
            end,
            span_sha256: hash(&DECODED.as_bytes()[start..end]),
            ..reference(bytes)
        };
        assert_eq!(
            check_bytes(&b, &[source(bytes)]),
            Err(Gap::NotLiteral),
            "{start}..{end}"
        );
    }
}

#[test]
fn each_selector_and_digest_is_required_independently() {
    let file = document();
    let bytes = file.as_bytes();
    let original = header(&reference(bytes));
    for (key, value) in [
        ("origin", json!("press:gold")),
        ("revision", json!(8)),
        ("session", json!("2dd1a9f9-129b-44d2-b4b9-8c14b5b5fc23")),
        ("message", json!("bud-1")),
        ("role", json!("user")),
        ("line", json!(2)),
        ("file_sha256", json!(hash(file.trim_end().as_bytes()))),
        ("content_sha256", json!(hash("iris-雪".as_bytes()))),
        ("span_sha256", json!(hash(DECODED.as_bytes()))),
    ] {
        let mut h = original.clone();
        h["binding"][key] = value;
        let b: Binding = serde_json::from_str(&h["binding"].to_string()).unwrap();
        assert_eq!(b.validate(), Ok(()));
        assert_eq!(
            check_bytes(&b, &[source(bytes)]),
            Err(Gap::Mismatch),
            "{key}"
        );
        unknown(request(&h.to_string(), bytes), "mismatch");
    }
    // Even with the correct digest, part of a UTF-8 scalar is not a span.
    for (start, end) in [(20, 26), (26, 28)] {
        let b = Binding {
            start,
            end,
            span_sha256: hash(&DECODED.as_bytes()[start..end]),
            ..reference(bytes)
        };
        assert!(check_bytes(&b, &[source(bytes)]).is_err());
    }
    let b = Binding {
        end: usize::MAX,
        ..reference(bytes)
    };
    assert!(check_bytes(&b, &[source(bytes)]).is_err());
}

fn invalid(change: impl FnOnce(&mut Binding)) {
    let file = document();
    let mut b = reference(file.as_bytes());
    change(&mut b);
    assert_eq!(b.validate(), Err(Gap::InvalidBinding));
    assert_eq!(
        check_bytes(&b, &[source(file.as_bytes())]),
        Err(Gap::InvalidBinding)
    );
}

#[test]
fn binding_validation_is_available_before_reading_any_source() {
    let original = reference(document().as_bytes());
    let mut b = original.clone();
    b.origin = "a".repeat(128);
    b.message = "4".into();
    b.line = 2;
    b.revision = 1;
    assert_eq!(b.validate(), Ok(()));
    assert_eq!(original.origin, ORIGIN);
    let too_long = "z".repeat(129);
    for bad in ["", "a b", "j/k", "å", too_long.as_str()] {
        invalid(|b| b.origin = bad.into());
        invalid(|b| b.message = bad.into());
    }
    for bad in [
        SESSION.replace('-', ""),
        SESSION.replace('-', "_"),
        SESSION.replace('a', "g"),
    ] {
        invalid(|b| b.session = bad);
    }
    invalid(|b| b.role = "system".into());
    invalid(|b| b.revision = 0);
    invalid(|b| b.line = 1);
    invalid(|b| b.start = b.end);
    invalid(|b| b.start = b.end + 1);
    for bad in [
        "a".repeat(63),
        "a".repeat(65),
        "A".repeat(64),
        "g".repeat(64),
    ] {
        invalid(|b| b.file_sha256 = bad.clone());
        invalid(|b| b.content_sha256 = bad.clone());
        invalid(|b| b.span_sha256 = bad);
    }
}

fn without_eof(h: &Value) -> Output {
    let mut child = spawn(&[VERIFY]);
    let mut writer = child.stdin.take().unwrap();
    writeln!(writer, "{h}").unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("verification waited for a payload after a conclusive header");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(writer);
    child.wait_with_output().unwrap()
}

#[test]
fn count_before_filtering_or_waiting_for_any_payload() {
    let file = document();
    let bytes = file.as_bytes();
    let b = reference(bytes);
    let other = Candidate {
        origin: "secret-ink",
        revision: 8,
        bytes: b"bad",
    };
    for (candidates, gap, reason) in [
        (vec![], Gap::Missing, "missing"),
        (
            vec![source(bytes), source(bytes)],
            Gap::Ambiguous,
            "ambiguous",
        ),
        (vec![other, source(bytes)], Gap::Ambiguous, "ambiguous"),
    ] {
        assert_eq!(check_bytes(&b, &candidates), Err(gap));
        let mut h = header(&b);
        h["candidates"] = Value::Array(
            candidates
                .iter()
                .map(|c| json!({"origin":c.origin, "revision":c.revision}))
                .collect(),
        );
        unknown(without_eof(&h), reason);
    }
}

#[test]
fn gaps_have_fixed_public_spellings() {
    for (gap, name) in [
        (Gap::Missing, "missing"),
        (Gap::Ambiguous, "ambiguous"),
        (Gap::InvalidBinding, "invalid_binding"),
        (Gap::Limit, "limit"),
        (Gap::Malformed, "malformed"),
        (Gap::Mismatch, "mismatch"),
        (Gap::NotLiteral, "not_literal"),
    ] {
        assert_eq!(json!(gap), name);
    }
}

fn positional(object: &Value, keys: &[&str]) -> Value {
    Value::Array(keys.iter().map(|&key| object[key].clone()).collect())
}

#[test]
fn binding_deserialization_requires_exactly_the_named_fields() {
    let b = header(&reference(document().as_bytes()))["binding"].clone();
    let reject = |raw: &str| assert!(serde_json::from_str::<Binding>(raw).is_err(), "{raw}");
    for key in b.as_object().unwrap().keys() {
        let mut changed = b.clone();
        changed.as_object_mut().unwrap().remove(key);
        reject(&changed.to_string());
        changed[key] = Value::Null;
        reject(&changed.to_string());
        reject(
            &b.to_string()
                .replacen('{', &format!(r#"{{"{key}":{},"#, b[key]), 1),
        );
    }
    reject(&b.to_string().replacen('{', r#"{"secret-ink":true,"#, 1));
    let keys = [
        "origin",
        "revision",
        "session",
        "message",
        "role",
        "line",
        "start",
        "end",
        "file_sha256",
        "content_sha256",
        "span_sha256",
    ];
    reject(&positional(&b, &keys).to_string());
    reject(&b.to_string().replace(r#""line":3"#, r#""line":"3""#));
}

#[test]
fn malformed_headers_fail_before_verification() {
    let file = document();
    let bytes = file.as_bytes();
    let h = header(&reference(bytes));
    let raw = h.to_string();
    let reject = |value: &str| check_output(&request(value, bytes), 2);
    for bad in [
        raw.replace(r#""schema":1"#, r#""schema":2"#),
        raw.replace(r#""schema":1"#, r#""schema":1,"schema":1"#),
        raw.replace(r#""line":3"#, r#""line":3,"l\u0069ne":3"#),
        raw.replace(r#""candidates":[{"#, r#""candidates":[{"revision":7,"#),
        format!("{raw} {{}}"),
        format!("{raw}\r"),
        json!([1, h["binding"], h["candidates"]]).to_string(),
    ] {
        reject(&bad);
    }
    for (path, key) in [
        ("", "schema"),
        ("/binding", "line"),
        ("/candidates/0", "revision"),
    ] {
        let mut changed = h.clone();
        changed
            .pointer_mut(path)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove(key);
        reject(&changed.to_string());
        for bad in [Value::Null, json!("secret-ink"), json!(true)] {
            changed.pointer_mut(path).unwrap()[key] = bad;
            reject(&changed.to_string());
        }
        let mut extra = h.clone();
        extra.pointer_mut(path).unwrap()["secret-ink"] = json!(1);
        reject(&extra.to_string());
    }
    for bad in [
        json!([[ORIGIN, 7]]),
        json!([null]),
        json!({"origin":ORIGIN,"revision":7}),
        json!([{"origin":ORIGIN,"revision":0}]),
        json!([{"origin":ORIGIN,"revision":7.0}]),
    ] {
        let mut changed = h.clone();
        changed["candidates"] = bad;
        reject(&changed.to_string());
    }
    check_output(&run(&[VERIFY], raw.as_bytes()), 2);
    check_output(&run(&[VERIFY], b"{\"secret-ink\":\"\xff\"}\n"), 2);
    for args in [[VERIFY, "/secret-ink"], [VERIFY, "--secret-ink"]] {
        check_output(&run(&args, b""), 2);
    }
}

#[track_caller]
fn malformed(file: &[u8]) {
    // Keep the raw digest correct, even for a damaged tail.
    assert_eq!(
        check_bytes(&reference(file), &[source(file)]),
        Err(Gap::Malformed)
    );
}

#[test]
fn reject_positional_records_and_payloads_even_with_all_fields() {
    let file = document();
    for row in [META, QUESTION] {
        let mut parsed: Value = serde_json::from_str(row).unwrap();
        let array = positional(&parsed, &["timestamp", "type", "payload"]);
        malformed(file.replace(row, &array.to_string()).as_bytes());
        let fields: &[&str] = if row == META {
            &["id", "session_id", "cwd"]
        } else {
            &["type", "id", "role", "content"]
        };
        parsed["payload"] = positional(&parsed["payload"], fields);
        malformed(file.replace(row, &parsed.to_string()).as_bytes());
    }
}

#[test]
fn reject_invalid_framing_metadata_and_calendar_values() {
    let file = document();
    malformed(file.trim_end().as_bytes());
    malformed(file.replace('\n', "\r\n").as_bytes());
    malformed(file.replacen('{', "{\r", 1).as_bytes());
    malformed(format!("{file}\n").as_bytes());
    for (before, after) in [
        ("session_meta", "response_item"),
        ("/studio", "studio"),
        (r#""cwd":"#, r#""extra":0,"cwd":"#),
        (r#""session_id":"#, r#""id":null,"session_id":"#),
        ("2024-02-29", "1900-02-29"),
        ("2024-02-29", "2024-04-31"),
        ("2024-02-29", "2024-13-01"),
        ("06:07:09Z", "24:07:09Z"),
        ("06:07:09Z", "06:60:09Z"),
        ("06:07:09Z", "06:07:60Z"),
        ("06:07:09Z", "06:07:09+00:00"),
        (".009Z", ".9Z"),
        (".009Z", ".0090Z"),
    ] {
        let damaged = file.replacen(before, after, 1);
        assert_ne!(file, damaged);
        malformed(damaged.as_bytes());
    }
    let disagreement = file.replacen(SESSION, "aa7e58d1-46c0-4afe-901d-3e22d855644a", 1);
    let bytes = disagreement.as_bytes();
    assert!(check_bytes(&reference(bytes), &[source(bytes)]).is_err());
}

#[test]
fn the_last_record_must_also_be_one_well_formed_message() {
    let file = document();
    let tail = QUESTION.replace("bud-1", "leaf-3");
    let too_long = "x".repeat(129);
    for (before, after) in [
        ("leaf-3", "bud-1"),
        ("leaf-3", "bad id"),
        ("leaf-3", ""),
        ("leaf-3", too_long.as_str()),
        ("response_item", "session_meta"),
        ("message", "note"),
        ("user", "assistant"),
        ("input_text", "output_text"),
        ("iris-雪?", ""),
        ("iris-雪?", r"\uD83C"),
        (r#""timestamp":"#, r#""extra":1,"timestamp":"#),
        (r#""payload":"#, r#""type":"response_item","payload":"#),
        (r#""role":"#, r#""role":"user","role":"#),
        (r#""content":"#, r#""extra":1,"content":"#),
        (r#""text":"#, r#""extra":1,"text":"#),
        (r#""text":"#, r#""te\u0078t":"secret-ink","text":"#),
        (r#""text":"iris-雪?""#, r#""text":null"#),
        (r#""text":"iris-雪?""#, r#""other":"iris-雪?""#),
        (
            r#"{"type":"input_text","text":"iris-雪?"}"#,
            r#"["input_text","iris-雪?"]"#,
        ),
        (
            r#""content":["#,
            r#""content":[{"type":"input_text","text":"more"},"#,
        ),
    ] {
        let damaged = tail.replace(before, after);
        assert_ne!(tail, damaged);
        malformed(format!("{file}{damaged}\n").as_bytes());
    }
    for suffix in [
        b"{\"secret-ink\":\n".as_slice(),
        b"\xff\n",
        b"null\n",
        b"[]\n",
    ] {
        let bytes = [file.as_bytes(), suffix].concat();
        malformed(&bytes);
        unknown(
            request(&header(&reference(&bytes)).to_string(), &bytes),
            "malformed",
        );
    }
}

fn sized_row(index: usize, size: usize) -> String {
    let row = format!("{}\n", QUESTION.replace("bud-1", &format!("reed-{index}")));
    let overhead = row.len() - "iris-雪?".len();
    row.replace("iris-雪?", &"r".repeat(size - overhead))
}

fn limited(file: &str) {
    let bytes = file.as_bytes();
    let b = reference(bytes);
    assert_eq!(check_bytes(&b, &[source(bytes)]), Err(Gap::Limit));
    unknown(request(&header(&b).to_string(), bytes), "limit");
}

#[test]
fn header_excludes_its_lf_but_records_include_theirs() {
    let file = document();
    let bytes = file.as_bytes();
    let h = header(&reference(bytes)).to_string();
    let padded = format!("{h:<16384}");
    assert_eq!(padded.len(), 16384);
    response(
        request(&padded, bytes),
        0,
        json!({
            "schema":1, "status":"bytes_match", "line":3, "decoded":[20,28], "raw":[566,574]
        }),
    );
    check_output(&request(&format!("{padded} "), bytes), 2);

    let exact = format!("{file}{}", sized_row(1, 65536));
    matched(&reference(exact.as_bytes()), exact.as_bytes(), [566, 574]);
    limited(&format!("{file}{}", sized_row(1, 65537)));
}

#[test]
fn metadata_counts_toward_the_record_limit() {
    let mut file = document();
    for index in 4..=2048 {
        file.push_str(&sized_row(index, 200));
    }
    assert_eq!(file.lines().count(), 2048);
    matched(&reference(file.as_bytes()), file.as_bytes(), [566, 574]);
    file.push_str(&sized_row(2049, 200));
    limited(&file);
}

#[test]
fn the_payload_has_its_own_inclusive_byte_limit() {
    assert_eq!(MAX_FILE_BYTES, 1_048_576);
    let mut file = document();
    for index in 0..15 {
        file.push_str(&sized_row(index, 65536));
    }
    let remaining = MAX_FILE_BYTES - file.len();
    let exact = format!("{file}{}", sized_row(15, remaining));
    assert_eq!(exact.len(), MAX_FILE_BYTES);
    matched(&reference(exact.as_bytes()), exact.as_bytes(), [566, 574]);
    limited(&format!("{file}{}", sized_row(15, remaining + 1)));
}

#[test]
fn a_failed_write_has_a_distinct_exit_code() {
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    let mut child = Command::new(BIN)
        .arg(VERIFY)
        .stdin(Stdio::piped())
        .stdout(writer)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let file = document();
    let h = header(&reference(file.as_bytes()));
    write!(child.stdin.take().unwrap(), "{h}\n{file}").unwrap();
    check_output(&child.wait_with_output().unwrap(), 3);
}

#[test]
fn verification_is_opt_in() {
    for flag in ["-h", "--help", "-V", "--version"] {
        let output = run(&[flag], b"");
        check_output(&output, 0);
        let text = String::from_utf8(output.stdout).unwrap();
        if matches!(flag, "-h" | "--help") {
            assert!(text.contains("search") && text.contains("trace"));
        } else {
            assert!(text.contains(env!("CARGO_PKG_VERSION")));
        }
    }
    for (command, status) in [("search", "candidates"), ("trace", "unknown")] {
        let args = [
            command,
            "--project",
            "loom",
            "--scope",
            "blue",
            "--id",
            "spindle",
        ];
        let output = run(&args, b"{\"type\":\"withdraw\",\"id\":\"spindle\"}\n");
        check_output(&output, 0);
        let body: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(body["status"], status);
        assert_eq!(body["evidence"], json!([]));
        response(
            run(&args, document().as_bytes()),
            2,
            json!({"schema":1, "error":"invalid_input"}),
        );
    }
}

mod unified_profile_tests {
    use super::*;
    use oxi_agent_sessions::codex::{
        ImportOptions, RolloutProfile, check_bytes_with_profile, import_rollout_with_profile,
    };

    const S2_SESSION: &str = "65c1ea98-24d1-440b-802f-3eb22975c4b1";
    const S2_HEADER: &str = concat!(
        r#"{"timestamp":"2032-03-01T01:00:00.000Z","ordinal":0,"type":"session_meta","payload":{"#,
        r#""id":"65c1ea98-24d1-440b-802f-3eb22975c4b1","session_id":"65c1ea98-24d1-440b-802f-3eb22975c4b1","#,
        r#""timestamp":"2032-02-28T06:00:00.100Z","cwd":"/paper/harbor","originator":"Beacon","#,
        r#""cli_version":"2.5","model_provider":"Kite","source":"cli","history_mode":"paginated","#,
        r#""base_instructions":{"text":""}}}"#,
    );
    const S2_USER: &str = concat!(
        r#"{"timestamp":"2032-03-01T01:02:03.456Z","ordinal":1,"type":"response_item","payload":{"#,
        r#""type":"message","id":"lamp.1:A_b-2","role":"user","content":["#,
        r#"{"type":"input_text","text":"Tilt the lantern 7°?"}]}}"#,
    );
    const S2_REPLY: &str = concat!(
        r#"{"timestamp":"2032-03-01T01:03:00.000Z","ordinal":2,"type":"response_item","payload":{"#,
        r#""type":"message","role":"assistant","content":[{"type":"output_text","text":"Keep the lantern level."}]}}"#,
    );

    const S3_SESSION: &str = "9a3f7c12-5b84-4e61-a210-1c8e4d7b2f90";
    const S3_HEADER: &str = concat!(
        r#"{"timestamp":"2026-06-15T10:00:00Z","type":"session_meta","payload":{"#,
        r#""id":"9a3f7c12-5b84-4e61-a210-1c8e4d7b2f90","session_id":"9a3f7c12-5b84-4e61-a210-1c8e4d7b2f90","#,
        r#""timestamp":"2026-06-15T09:59:58.250Z","cwd":"/studio/kiln","originator":"cli","#,
        r#""git_branch":"main","git":{"commit":"abcdef0","dirty":false}}}"#,
    );
    const S3_TURN: &str = r#"{"timestamp":"2026-06-15T10:00:01Z","type":"turn_context","payload":{"cwd":"/studio/kiln","approval_policy":"never","sandbox":"read-only"}}"#;
    const S3_DEV: &str = r#"{"timestamp":"2026-06-15T10:00:02.100Z","type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"Internal developer instructions."}]}}"#;
    const S3_USER: &str = concat!(
        r#"{"timestamp":"2026-06-15T10:00:03.500Z","type":"response_item","payload":{"#,
        r#""type":"message","id":"q-multi-1","role":"user","content":["#,
        r#"{"type":"input_text","text":"First line \u00e9 part"},"#,
        r#"{"type":"input_text","text":"Second \uD83C\uDF3F target-word tail"}]}}"#,
    );
    const S3_REASONING: &str = r#"{"timestamp":"2026-06-15T10:00:04Z","type":"response_item","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"checking"}]}}"#;
    const S3_CALL: &str = r#"{"timestamp":"2026-06-15T10:00:05Z","type":"response_item","payload":{"type":"function_call","name":"read_file","arguments":"{}","call_id":"call_1"}}"#;
    const S3_CALL_OUT: &str = r#"{"timestamp":"2026-06-15T10:00:06Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_1","output":"ok"}}"#;
    const S3_EVENT: &str = r#"{"timestamp":"2026-06-15T10:00:07.001Z","type":"event_msg","payload":{"type":"token_count","total":42}}"#;
    const S3_REPLY: &str = concat!(
        r#"{"timestamp":"2026-06-15T10:00:08Z","type":"response_item","payload":{"#,
        r#""type":"message","id":"a-multi-2","role":"assistant","content":["#,
        r#"{"type":"output_text","text":"Part alpha"},"#,
        r#"{"type":"output_text","text":"Part beta: glaze-oak"}]}}"#,
    );

    fn s2_document() -> String {
        format!("{S2_HEADER}\n{S2_USER}\n{S2_REPLY}\n")
    }

    fn s3_document() -> String {
        format!(
            "{S3_HEADER}\n{S3_TURN}\n{S3_DEV}\n{S3_USER}\n{S3_REASONING}\n{S3_CALL}\n{S3_CALL_OUT}\n{S3_EVENT}\n{S3_REPLY}\n"
        )
    }

    fn header_with_profile(b: &Binding, origin: &str, revision: u64, profile: Value) -> Value {
        json!({
            "schema": 1,
            "profile": profile,
            "binding": {
                "origin": b.origin, "revision": b.revision, "session": b.session,
                "message": b.message, "role": b.role, "line": b.line,
                "start": b.start, "end": b.end, "file_sha256": b.file_sha256,
                "content_sha256": b.content_sha256, "span_sha256": b.span_sha256
            },
            "candidates": [{"origin": origin, "revision": revision}]
        })
    }

    fn unified_matched(b: &Binding, file: &[u8], raw: [usize; 2]) {
        let decoded = [b.start, b.end];
        let cand = Candidate {
            origin: &b.origin,
            revision: b.revision,
            bytes: file,
        };
        assert_eq!(
            check_bytes_with_profile(b, &[cand], RolloutProfile::Unified),
            Ok(Offsets {
                line: b.line,
                decoded,
                raw
            })
        );
        let h = header_with_profile(b, &b.origin, b.revision, json!("unified"));
        response(
            request(&h.to_string(), file),
            0,
            json!({
                "schema": 1, "status": "bytes_match", "line": b.line, "decoded": decoded, "raw": raw
            }),
        );
    }

    #[test]
    fn verify_header_profile_defaults_to_strict_and_rejects_null_or_bad_values() {
        let s1 = document();
        let bytes = s1.as_bytes();
        let b = reference(bytes);
        // Explicit "strict" succeeds on S1.
        let strict_hdr = header_with_profile(&b, ORIGIN, 7, json!("strict"));
        response(
            request(&strict_hdr.to_string(), bytes),
            0,
            json!({
                "schema": 1, "status": "bytes_match", "line": 3, "decoded": [20, 28], "raw": [566, 574]
            }),
        );
        // Explicit "unified" also succeeds on S1.
        unified_matched(&b, bytes, [566, 574]);

        // Explicit null, externally tagged enum, invalid name, non-string, and duplicate key fail closed.
        for bad_profile in [
            Value::Null,
            json!({"strict": null}),
            json!("other"),
            json!(1),
        ] {
            let h = header_with_profile(&b, ORIGIN, 7, bad_profile);
            response(
                request(&h.to_string(), bytes),
                2,
                json!({"schema": 1, "status": "unknown", "reason": "invalid_header"}),
            );
        }
        let dup = strict_hdr.to_string().replace(
            r#""profile":"strict""#,
            r#""profile":"strict","\u0070rofile":"strict""#,
        );
        response(
            request(&dup, bytes),
            2,
            json!({"schema": 1, "status": "unknown", "reason": "invalid_header"}),
        );
    }

    #[test]
    fn unified_profile_round_trips_s1_s2_and_s3_with_import_and_verify() {
        let opts = ImportOptions {
            origin: "Bay-7".into(),
            revision: 5,
            project: "harbor".into(),
            scope: "pier".into(),
            tick: 10,
        };

        // S1: strict verify-codex rollout now imports cleanly under Unified and verifies back.
        let s1 = document();
        let s1_imported =
            import_rollout_with_profile(s1.as_bytes(), &opts, RolloutProfile::Unified).unwrap();
        assert_eq!(s1_imported.records.len(), 2);
        let s1_reply_text = match &s1_imported.records[1] {
            oxi_agent_sessions::Record::Event { event } => &event.text,
            _ => panic!("expected event"),
        };
        assert_eq!(s1_reply_text, DECODED);
        let s1_b = Binding {
            origin: opts.origin.clone(),
            revision: u64::from(opts.revision),
            session: SESSION.into(),
            message: s1_imported.locations[1].message_id.clone().unwrap(),
            role: "assistant".into(),
            line: s1_imported.locations[1].line,
            start: 20,
            end: 28,
            file_sha256: s1_imported.file_sha256.clone(),
            content_sha256: hash(s1_reply_text.as_bytes()),
            span_sha256: hash("iris-雪".as_bytes()),
        };
        unified_matched(&s1_b, s1.as_bytes(), [566, 574]);
        assert_eq!(&s1[566..574], "iris-雪");

        // S2: strict import-codex rollout (with ordinal + optional id) verifies under Unified,
        // both for message with explicit id (line 2) and message with local line locator (line 3),
        // while remaining rejected under Strict verify-codex.
        let s2 = s2_document();
        let s2_imported =
            import_rollout_with_profile(s2.as_bytes(), &opts, RolloutProfile::Unified).unwrap();
        assert_eq!(s2_imported.records.len(), 2);
        let s2_user_text = "Tilt the lantern 7°?";
        let s2_user_start = s2_user_text.find("lantern").unwrap();
        let s2_user_end = s2_user_start + "lantern".len();
        let s2_user_raw = s2.find("lantern").unwrap();
        let s2_b_user = Binding {
            origin: opts.origin.clone(),
            revision: u64::from(opts.revision),
            session: S2_SESSION.into(),
            message: s2_imported.locations[0].message_id.clone().unwrap(),
            role: "user".into(),
            line: s2_imported.locations[0].line,
            start: s2_user_start,
            end: s2_user_end,
            file_sha256: s2_imported.file_sha256.clone(),
            content_sha256: hash(s2_user_text.as_bytes()),
            span_sha256: hash(b"lantern"),
        };
        unified_matched(
            &s2_b_user,
            s2.as_bytes(),
            [s2_user_raw, s2_user_raw + "lantern".len()],
        );
        // Strict profile still rejects S2 because of ordinal + extra header fields.
        assert_eq!(
            check_bytes(
                &s2_b_user,
                &[Candidate {
                    origin: &s2_b_user.origin,
                    revision: s2_b_user.revision,
                    bytes: s2.as_bytes()
                }]
            ),
            Err(Gap::Malformed)
        );
        // Line 3 has no payload.id; verify via its imported local locator `l:<revision>:<line>`.
        let s2_reply_native = match &s2_imported.records[1] {
            oxi_agent_sessions::Record::Event { event } => event.native.clone(),
            _ => panic!("expected event"),
        };
        assert_eq!(s2_reply_native, "l:5:3");
        let s2_reply_text = "Keep the lantern level.";
        let level_start = s2_reply_text.find("level").unwrap();
        let level_end = level_start + "level".len();
        let level_raw = s2.find("level").unwrap();
        let s2_b_reply = Binding {
            origin: opts.origin.clone(),
            revision: u64::from(opts.revision),
            session: S2_SESSION.into(),
            message: s2_reply_native,
            role: "assistant".into(),
            line: s2_imported.locations[1].line,
            start: level_start,
            end: level_end,
            file_sha256: s2_imported.file_sha256.clone(),
            content_sha256: hash(s2_reply_text.as_bytes()),
            span_sha256: hash(b"level"),
        };
        unified_matched(&s2_b_reply, s2.as_bytes(), [level_raw, level_raw + 5]);

        // S3: extended Codex rollout with extra header keys, skipped rows, and multi-part content.
        let s3 = s3_document();
        let s3_imported =
            import_rollout_with_profile(s3.as_bytes(), &opts, RolloutProfile::Unified).unwrap();
        assert_eq!(s3_imported.records.len(), 2);
        assert_eq!(s3_imported.locations[0].line, 4);
        assert_eq!(s3_imported.locations[1].line, 9);

        let user_text = match &s3_imported.records[0] {
            oxi_agent_sessions::Record::Event { event } => event.text.clone(),
            _ => panic!("expected event"),
        };
        assert_eq!(user_text, "First line é part\nSecond 🌿 target-word tail");

        // Literal span inside part 0 (after escape `\u00e9`).
        let part0_start = user_text.find("part").unwrap();
        let part0_end = part0_start + "part".len();
        let part0_raw = s3.find("part\"}").unwrap();
        let b_part0 = Binding {
            origin: opts.origin.clone(),
            revision: u64::from(opts.revision),
            session: S3_SESSION.into(),
            message: "q-multi-1".into(),
            role: "user".into(),
            line: 4,
            start: part0_start,
            end: part0_end,
            file_sha256: s3_imported.file_sha256.clone(),
            content_sha256: hash(user_text.as_bytes()),
            span_sha256: hash(b"part"),
        };
        unified_matched(&b_part0, s3.as_bytes(), [part0_raw, part0_raw + 4]);

        // Literal span inside part 1 (after surrogate escape `\uD83C\uDF3F` in part 1).
        let part1_start = user_text.find("target-word").unwrap();
        let part1_end = part1_start + "target-word".len();
        let part1_raw = s3.find("target-word").unwrap();
        let b_part1 = Binding {
            start: part1_start,
            end: part1_end,
            span_sha256: hash(b"target-word"),
            ..b_part0.clone()
        };
        unified_matched(
            &b_part1,
            s3.as_bytes(),
            [part1_raw, part1_raw + "target-word".len()],
        );
        assert_eq!(
            &s3[part1_raw..part1_raw + "target-word".len()],
            "target-word"
        );

        // Literal span inside line 9 (multi-part assistant message after skipped rows).
        let reply_text = match &s3_imported.records[1] {
            oxi_agent_sessions::Record::Event { event } => event.text.clone(),
            _ => panic!("expected event"),
        };
        assert_eq!(reply_text, "Part alpha\nPart beta: glaze-oak");
        let oak_start = reply_text.find("glaze-oak").unwrap();
        let oak_end = oak_start + "glaze-oak".len();
        let oak_raw = s3.find("glaze-oak").unwrap();
        let b_reply = Binding {
            origin: opts.origin.clone(),
            revision: u64::from(opts.revision),
            session: S3_SESSION.into(),
            message: "a-multi-2".into(),
            role: "assistant".into(),
            line: 9,
            start: oak_start,
            end: oak_end,
            file_sha256: s3_imported.file_sha256.clone(),
            content_sha256: hash(reply_text.as_bytes()),
            span_sha256: hash(b"glaze-oak"),
        };
        unified_matched(&b_reply, s3.as_bytes(), [oak_raw, oak_raw + 9]);

        // Cross-part span (spanning the synthetic '\n' between part 0 and part 1) -> NotLiteral!
        let cross_start = user_text.find("part\nSecond").unwrap();
        let cross_end = cross_start + "part\nSecond".len();
        let b_cross = Binding {
            start: cross_start,
            end: cross_end,
            span_sha256: hash(b"part\nSecond"),
            ..b_part0.clone()
        };
        let cand = Candidate {
            origin: &b_cross.origin,
            revision: b_cross.revision,
            bytes: s3.as_bytes(),
        };
        assert_eq!(
            check_bytes_with_profile(&b_cross, &[cand], RolloutProfile::Unified),
            Err(Gap::NotLiteral)
        );
        let cross_hdr = header_with_profile(
            &b_cross,
            &b_cross.origin,
            b_cross.revision,
            json!("unified"),
        );
        unknown(
            request(&cross_hdr.to_string(), s3.as_bytes()),
            "not_literal",
        );

        // Exact synthetic '\n' separator alone -> NotLiteral!
        let sep_start = user_text.find('\n').unwrap();
        let b_sep = Binding {
            start: sep_start,
            end: sep_start + 1,
            span_sha256: hash(b"\n"),
            ..b_part0.clone()
        };
        assert_eq!(
            check_bytes_with_profile(
                &b_sep,
                &[Candidate {
                    origin: &b_sep.origin,
                    revision: b_sep.revision,
                    bytes: s3.as_bytes(),
                }],
                RolloutProfile::Unified,
            ),
            Err(Gap::NotLiteral)
        );

        // Span crossing an escape inside part 1 (`🌿`) -> NotLiteral!
        let esc_start = user_text.find("🌿").unwrap();
        let esc_end = esc_start + "🌿".len();
        let b_esc = Binding {
            start: esc_start,
            end: esc_end,
            span_sha256: hash("🌿".as_bytes()),
            ..b_part0.clone()
        };
        assert_eq!(
            check_bytes_with_profile(
                &b_esc,
                &[Candidate {
                    origin: &b_esc.origin,
                    revision: b_esc.revision,
                    bytes: s3.as_bytes(),
                }],
                RolloutProfile::Unified,
            ),
            Err(Gap::NotLiteral)
        );

        // Targeting a skipped row (e.g., line 3 developer message) returns Mismatch.
        let b_skipped = Binding { line: 3, ..b_part0 };
        assert_eq!(
            check_bytes_with_profile(
                &b_skipped,
                &[Candidate {
                    origin: &b_skipped.origin,
                    revision: b_skipped.revision,
                    bytes: s3.as_bytes(),
                }],
                RolloutProfile::Unified,
            ),
            Err(Gap::Mismatch)
        );
    }

    #[test]
    fn unified_verify_rejects_duplicate_keys_in_extra_header_and_skipped_rows() {
        let s3 = s3_document();
        let base_binding = |bytes: &[u8]| Binding {
            origin: ORIGIN.into(),
            revision: 7,
            session: S3_SESSION.into(),
            message: "a-multi-2".into(),
            role: "assistant".into(),
            line: 9,
            start: 0,
            end: 4,
            file_sha256: hash(bytes),
            content_sha256: hash(b"Part alpha\nPart beta: glaze-oak"),
            span_sha256: hash(b"Part"),
        };
        for (before, after) in [
            (
                r#""git_branch":"main""#,
                r#""git_branch":"main","git_branch":"dev""#,
            ),
            (r#""dirty":false"#, r#""dirty":false,"d\u0069rty":true"#),
            (
                r#""sandbox":"read-only""#,
                r#""sandbox":"read-only","sandbox":"write""#,
            ),
            (r#""total":42"#, r#""total":42,"t\u006ftal":43"#),
            (
                r#""call_id":"call_1""#,
                r#""call_id":"call_1","call_id":"call_2""#,
            ),
            (r#""output":"ok""#, r#""output":"ok","output":"no""#),
            (
                r#""type":"summary_text""#,
                r#""type":"summary_text","type":"other""#,
            ),
            (
                r#""Internal developer instructions.""#,
                r#""Internal developer instructions.","text":"dup""#,
            ),
            (r#""type":"event_msg""#, r#""type":"unknown_event""#),
            (r#""type":"reasoning""#, r#""type":"unknown_item""#),
            (r#""role":"developer""#, r#""role":"system""#),
            (
                r#""timestamp":"2026-06-15T09:59:58.250Z""#,
                r#""timestamp":"2026-02-29T00:00:00Z""#,
            ),
        ] {
            let damaged = s3.replacen(before, after, 1);
            assert_ne!(damaged, s3, "{before}");
            let bytes = damaged.as_bytes();
            let b = base_binding(bytes);
            assert_eq!(
                check_bytes_with_profile(&b, &[source(bytes)], RolloutProfile::Unified),
                Err(Gap::Malformed),
                "{before}"
            );
            let h = header_with_profile(&b, ORIGIN, 7, json!("unified"));
            unknown(request(&h.to_string(), bytes), "malformed");
        }

        // Duplicate escaped ordinal on a skipped row also fails closed.
        let dup_ord = format!(
            "{}\n{}\n{}\n",
            S3_HEADER.replacen(
                r#""type":"session_meta""#,
                r#""ordinal":0,"type":"session_meta""#,
                1
            ),
            S3_TURN.replacen(
                r#""type":"turn_context""#,
                r#""ordinal":1,"\u006frdinal":1,"type":"turn_context""#,
                1
            ),
            S3_REPLY.replacen(
                r#""type":"response_item""#,
                r#""ordinal":2,"type":"response_item""#,
                1
            ),
        );
        let b_dup = base_binding(dup_ord.as_bytes());
        assert_eq!(
            check_bytes_with_profile(
                &b_dup,
                &[source(dup_ord.as_bytes())],
                RolloutProfile::Unified
            ),
            Err(Gap::Malformed)
        );
    }

    #[test]
    fn unified_verify_handles_adversarial_multipart_keys_and_bounds() {
        // Part 0 has "text" before "type" and contains a quoted `"text":"trap"` substring;
        // Part 1 uses an escaped `"\u0074ext"` key; id length boundary is 128 OK / 129 Malformed.
        let max_id = "m".repeat(128);
        let msg = format!(
            concat!(
                r#"{{"timestamp":"2026-06-15T10:00:08Z","type":"response_item","payload":{{"#,
                r#""type":"message","id":"{}","role":"assistant","content":["#,
                r#"{{"text":"say \"text\":\"trap\"","type":"output_text"}},"#,
                r#"{{"type":"output_text","\u0074ext":"needle-ok"}}]}}}}"#,
            ),
            max_id
        );
        let file = format!("{S3_HEADER}\n{msg}\n");
        let decoded = "say \"text\":\"trap\"\nneedle-ok";
        let start = decoded.find("needle-ok").unwrap();
        let end = start + "needle-ok".len();
        let raw = file.find("needle-ok").unwrap();
        let b = Binding {
            origin: ORIGIN.into(),
            revision: 7,
            session: S3_SESSION.into(),
            message: max_id.clone(),
            role: "assistant".into(),
            line: 2,
            start,
            end,
            file_sha256: hash(file.as_bytes()),
            content_sha256: hash(decoded.as_bytes()),
            span_sha256: hash(b"needle-ok"),
        };
        unified_matched(&b, file.as_bytes(), [raw, raw + 9]);

        let over_id = file.replace(&max_id, &"m".repeat(129));
        let b_over = Binding {
            file_sha256: hash(over_id.as_bytes()),
            ..b.clone()
        };
        assert_eq!(
            check_bytes_with_profile(
                &b_over,
                &[source(over_id.as_bytes())],
                RolloutProfile::Unified
            ),
            Err(Gap::Malformed)
        );

        // S4 line count boundary (2048 OK / 2049 Limit) under unified verify-codex.
        let mut lines_2048 = file.clone();
        for _ in 2..2048 {
            lines_2048.push_str(S3_EVENT);
            lines_2048.push('\n');
        }
        assert_eq!(lines_2048.lines().count(), 2048);
        let b_2048 = Binding {
            file_sha256: hash(lines_2048.as_bytes()),
            ..b.clone()
        };
        unified_matched(&b_2048, lines_2048.as_bytes(), [raw, raw + 9]);
        let lines_2049 = format!("{lines_2048}{S3_EVENT}\n");
        let b_2049 = Binding {
            file_sha256: hash(lines_2049.as_bytes()),
            ..b
        };
        assert_eq!(
            check_bytes_with_profile(
                &b_2049,
                &[source(lines_2049.as_bytes())],
                RolloutProfile::Unified
            ),
            Err(Gap::Limit)
        );
    }

    #[test]
    fn verify_telemetry_reconciles_all_outcomes_skipped_kinds_and_opt_in_byte_exactness() {
        use oxi_agent_sessions::codex::{
            SkippedRowCounts, VerifyOutcome, VerifyTelemetry, check_bytes_with_telemetry,
        };

        // 1 header + 11 skipped rows (distinct count per kind) + 2 messages = 14 lines.
        let file = format!(
            "{S3_HEADER}\n{S3_TURN}\n{S3_TURN}\n{S3_EVENT}\n{S3_CALL}\n{S3_CALL}\n{S3_CALL}\n\
             {S3_CALL_OUT}\n{S3_CALL_OUT}\n{S3_REASONING}\n{S3_DEV}\n{S3_DEV}\n{S3_USER}\n{S3_REPLY}\n"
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
        let reply_text = "Part alpha\nPart beta: glaze-oak";
        let oak_start = reply_text.find("glaze-oak").unwrap();
        let oak_end = oak_start + "glaze-oak".len();
        let oak_raw = file.find("glaze-oak").unwrap();
        let b = Binding {
            origin: ORIGIN.into(),
            revision: 7,
            session: S3_SESSION.into(),
            message: "a-multi-2".into(),
            role: "assistant".into(),
            line: 14,
            start: oak_start,
            end: oak_end,
            file_sha256: hash(bytes),
            content_sha256: hash(reply_text.as_bytes()),
            span_sha256: hash(b"glaze-oak"),
        };

        // Library BytesMatch under Unified.
        let (res, tel) = check_bytes_with_telemetry(&b, &[source(bytes)], RolloutProfile::Unified);
        assert_eq!(
            res,
            Ok(Offsets {
                line: 14,
                decoded: [oak_start, oak_end],
                raw: [oak_raw, oak_raw + 9],
            })
        );
        assert_eq!(
            tel,
            VerifyTelemetry {
                schema: 1,
                profile: RolloutProfile::Unified,
                candidate_count: 1,
                scanned_lines: 14,
                file_bytes: bytes.len(),
                rows_skipped_non_message: 11,
                rows_skipped_by_kind: expected_skipped,
                outcome: VerifyOutcome::BytesMatch,
            }
        );

        // Library outcomes: Missing, Ambiguous, InvalidBinding, Mismatch, NotLiteral, Malformed, Limit.
        let (r_miss, t_miss) = check_bytes_with_telemetry(&b, &[], RolloutProfile::Unified);
        assert_eq!(r_miss, Err(Gap::Missing));
        assert_eq!(t_miss.candidate_count, 0);
        assert_eq!(t_miss.file_bytes, 0);
        assert_eq!(t_miss.scanned_lines, 0);
        assert_eq!(t_miss.outcome, VerifyOutcome::Missing);

        let (r_amb, t_amb) = check_bytes_with_telemetry(
            &b,
            &[source(bytes), source(bytes)],
            RolloutProfile::Unified,
        );
        assert_eq!(r_amb, Err(Gap::Ambiguous));
        assert_eq!(t_amb.candidate_count, 2);
        assert_eq!(t_amb.file_bytes, 0);
        assert_eq!(t_amb.scanned_lines, 0);
        assert_eq!(t_amb.outcome, VerifyOutcome::Ambiguous);

        let mut bad_binding = b.clone();
        bad_binding.line = 1;
        let (r_inv, t_inv) =
            check_bytes_with_telemetry(&bad_binding, &[source(bytes)], RolloutProfile::Unified);
        assert_eq!(r_inv, Err(Gap::InvalidBinding));
        assert_eq!(t_inv.outcome, VerifyOutcome::InvalidBinding);
        assert_eq!(t_inv.scanned_lines, 0);
        assert_eq!(t_inv.file_bytes, bytes.len());

        let mut mismatch_b = b.clone();
        mismatch_b.span_sha256 = "0".repeat(64);
        let (r_mm, t_mm) =
            check_bytes_with_telemetry(&mismatch_b, &[source(bytes)], RolloutProfile::Unified);
        assert_eq!(r_mm, Err(Gap::Mismatch));
        assert_eq!(t_mm.outcome, VerifyOutcome::Mismatch);
        assert_eq!(t_mm.scanned_lines, 14);
        assert_eq!(t_mm.rows_skipped_by_kind, expected_skipped);

        let cross_start = reply_text.find("alpha\nPart").unwrap();
        let cross_end = cross_start + "alpha\nPart".len();
        let cross_b = Binding {
            start: cross_start,
            end: cross_end,
            span_sha256: hash(b"alpha\nPart"),
            ..b.clone()
        };
        let (r_nl, t_nl) =
            check_bytes_with_telemetry(&cross_b, &[source(bytes)], RolloutProfile::Unified);
        assert_eq!(r_nl, Err(Gap::NotLiteral));
        assert_eq!(t_nl.outcome, VerifyOutcome::NotLiteral);
        assert_eq!(t_nl.scanned_lines, 14);
        assert_eq!(t_nl.rows_skipped_non_message, 11);

        let bad_file = format!("{S3_HEADER}\n{S3_TURN}\nnot-json\n");
        let (r_mal, t_mal) =
            check_bytes_with_telemetry(&b, &[source(bad_file.as_bytes())], RolloutProfile::Unified);
        assert_eq!(r_mal, Err(Gap::Malformed));
        assert_eq!(t_mal.outcome, VerifyOutcome::Malformed);
        assert_eq!(t_mal.scanned_lines, 3);
        assert_eq!(t_mal.rows_skipped_by_kind.turn_context, 1);
        assert_eq!(t_mal.rows_skipped_non_message, 1);

        let oversized = vec![b'x'; MAX_FILE_BYTES + 1];
        let (r_lim, t_lim) =
            check_bytes_with_telemetry(&b, &[source(&oversized)], RolloutProfile::Strict);
        assert_eq!(r_lim, Err(Gap::Limit));
        assert_eq!(t_lim.outcome, VerifyOutcome::Limit);
        assert_eq!(t_lim.profile, RolloutProfile::Strict);
        assert_eq!(t_lim.file_bytes, MAX_FILE_BYTES + 1);
        assert_eq!(t_lim.scanned_lines, 0);

        // Strict BytesMatch counts scanned_lines and zero skipped rows.
        let s1 = document();
        let s1_b = reference(s1.as_bytes());
        let (r_s1, t_s1) =
            check_bytes_with_telemetry(&s1_b, &[source(s1.as_bytes())], RolloutProfile::Strict);
        assert!(r_s1.is_ok());
        assert_eq!(t_s1.profile, RolloutProfile::Strict);
        assert_eq!(t_s1.scanned_lines, 3);
        assert_eq!(t_s1.rows_skipped_non_message, 0);
        assert_eq!(t_s1.rows_skipped_by_kind, SkippedRowCounts::default());
        assert_eq!(t_s1.outcome, VerifyOutcome::BytesMatch);

        // CLI byte-exactness: omitted and explicit false produce identical stdout and empty stderr;
        // emit_telemetry=true produces identical stdout + VerifyTelemetry on stderr for BOTH exit 0 and exit 1!
        let base_hdr = header_with_profile(&b, ORIGIN, 7, json!("unified"));
        let mut false_hdr = base_hdr.clone();
        false_hdr["emit_telemetry"] = json!(false);
        let mut true_hdr = base_hdr.clone();
        true_hdr["emit_telemetry"] = json!(true);

        let out_default = request(&base_hdr.to_string(), bytes);
        let out_false = request(&false_hdr.to_string(), bytes);
        let out_true = request(&true_hdr.to_string(), bytes);
        assert_eq!(out_default.status.code(), Some(0));
        assert_eq!(out_false.status.code(), Some(0));
        assert_eq!(out_true.status.code(), Some(0));
        assert!(out_default.stderr.is_empty());
        assert!(out_false.stderr.is_empty());
        assert_eq!(out_default.stdout, out_false.stdout);
        assert_eq!(out_default.stdout, out_true.stdout);
        let cli_tel: VerifyTelemetry = serde_json::from_slice(&out_true.stderr).unwrap();
        assert_eq!(cli_tel, tel);

        // Exit 1 (`not_literal` and `missing`) with emit_telemetry=true emits VerifyTelemetry on stderr.
        let nl_hdr_default = header_with_profile(&cross_b, ORIGIN, 7, json!("unified"));
        let mut nl_hdr_true = nl_hdr_default.clone();
        nl_hdr_true["emit_telemetry"] = json!(true);
        let nl_without = request(&nl_hdr_default.to_string(), bytes);
        let nl_with = request(&nl_hdr_true.to_string(), bytes);
        assert_eq!(nl_without.status.code(), Some(1));
        assert_eq!(nl_with.status.code(), Some(1));
        assert!(nl_without.stderr.is_empty());
        assert_eq!(nl_with.stdout, nl_without.stdout);
        let nl_tel: VerifyTelemetry = serde_json::from_slice(&nl_with.stderr).unwrap();
        assert_eq!(nl_tel, t_nl);

        let mut miss_hdr = true_hdr.clone();
        miss_hdr["candidates"] = json!([]);
        let miss_out = request(&miss_hdr.to_string(), b"");
        assert_eq!(miss_out.status.code(), Some(1));
        let miss_tel: VerifyTelemetry = serde_json::from_slice(&miss_out.stderr).unwrap();
        assert_eq!(miss_tel, t_miss);

        // Exit 2 (`invalid_header`) keeps stderr empty even when emit_telemetry=true.
        let mut bad_schema = true_hdr.clone();
        bad_schema["schema"] = json!(2);
        let inv_out = request(&bad_schema.to_string(), bytes);
        assert_eq!(inv_out.status.code(), Some(2));
        assert!(inv_out.stderr.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&inv_out.stdout).unwrap(),
            json!({"schema": 1, "status": "unknown", "reason": "invalid_header"})
        );

        // Closed stderr pipe on opted-in verify-codex exits 3 cleanly.
        #[cfg(unix)]
        {
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let mut child = Command::new(BIN)
                .arg(VERIFY)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(writer)
                .spawn()
                .unwrap();
            let payload = [true_hdr.to_string().as_bytes(), b"\n", bytes].concat();
            child.stdin.take().unwrap().write_all(&payload).unwrap();
            let out = child.wait_with_output().unwrap();
            assert_eq!(out.status.code(), Some(3));
        }
    }

    #[test]
    fn verify_header_rejects_invalid_or_duplicate_emit_telemetry_and_extra_cli_flag() {
        let s1 = document();
        let bytes = s1.as_bytes();
        let b = reference(bytes);
        let base = header(&b);

        for bad_val in [Value::Null, json!("true"), json!(1), json!([]), json!({})] {
            let mut h = base.clone();
            h["emit_telemetry"] = bad_val;
            let out = request(&h.to_string(), bytes);
            assert_eq!(out.status.code(), Some(2));
            assert!(out.stderr.is_empty());
            assert_eq!(
                serde_json::from_slice::<Value>(&out.stdout).unwrap(),
                json!({"schema": 1, "status": "unknown", "reason": "invalid_header"})
            );
        }

        let mut with_flag = base;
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
            let out = request(&dup, bytes);
            assert_eq!(out.status.code(), Some(2));
            assert!(out.stderr.is_empty());
            assert_eq!(
                serde_json::from_slice::<Value>(&out.stdout).unwrap(),
                json!({"schema": 1, "status": "unknown", "reason": "invalid_header"})
            );
        }

        // Extra CLI argument --emit-telemetry on verify-codex stays rejected.
        let extra = run(&[VERIFY, "--emit-telemetry"], b"");
        assert_eq!(extra.status.code(), Some(2));
        assert!(extra.stderr.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&extra.stdout).unwrap(),
            json!({"schema": 1, "error": "invalid_query"})
        );
    }
}
