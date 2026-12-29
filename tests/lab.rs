//! Opt-in offline CLI evaluation. See research/occurrences/v1/protocol.md.

use oxi_agent_sessions::{Anchor, Mode, Response, Status};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

const CLI: &str = env!("CARGO_BIN_EXE_oxi-agent-sessions");
const LOCK: &str = "research/occurrences/v1/lock.json";
const FIXTURE: &str = "research/occurrences/v1/fixture.json";
const GOLD: &str = "fixtures/gold.json";

#[derive(Deserialize)]
struct Schedule {
    version: u8,
    modes: [Mode; 2],
    project: String,
    max_reads: usize,
    max_bytes: usize,
    tasks: [Task; 12],
}

#[derive(Deserialize)]
struct Task {
    file: String,
    #[serde(flatten)]
    query: Query,
}

#[derive(Debug, Deserialize, PartialEq)]
struct Query {
    scope: String,
    anchor: Anchor,
    valid_at: u64,
    known_at: u64,
}

#[derive(Deserialize)]
struct Gold {
    name: String,
    project: String,
    #[serde(flatten)]
    query: Query,
    required: Vec<String>,
    status: Status,
    current: Option<String>,
}

fn sha(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

fn fresh_directory() -> PathBuf {
    let path = PathBuf::from(std::env::var_os("LAB_OUT").expect("set LAB_OUT"));
    assert!(path.is_absolute(), "LAB_OUT must be absolute");
    let parent = path.parent().unwrap().canonicalize().unwrap();
    let out = parent.join(path.file_name().unwrap());
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .unwrap();
    assert!(
        !out.starts_with(root),
        "LAB_OUT must be outside the checkout"
    );
    fs::create_dir(&out).expect("LAB_OUT must be a new directory");
    out
}

fn save(path: PathBuf, value: &Value) {
    writeln!(File::create_new(path).unwrap(), "{value}").unwrap();
}

fn preflight(out: &Path) -> (Schedule, String) {
    let lock = fs::read(LOCK).unwrap();
    let digest = sha(&lock);
    assert_eq!(
        digest,
        "10b99a085be851c2519d6b37a8bef6c292fdfdf0749164953835d7cb10cd75c1"
    );
    let hashes: BTreeMap<String, String> = serde_json::from_slice(&lock).unwrap();
    let checked = |path: &str| {
        let bytes = fs::read(path).unwrap();
        assert_eq!(sha(&bytes), hashes[path], "{path}");
        bytes
    };
    checked("research/occurrences/v1/protocol.md");
    checked(GOLD);
    let plan: Schedule = serde_json::from_slice(&checked(FIXTURE)).unwrap();
    assert_eq!(plan.version, 1);
    assert_eq!(plan.modes, [Mode::Search, Mode::Trace]);
    assert_eq!((plan.max_reads, plan.max_bytes), (6, 8192));
    let mut files = BTreeSet::new();
    for task in &plan.tasks {
        assert!(files.insert(&task.file));
        checked(&task.file);
    }
    let sources = fs::read_dir("src")
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "rs"))
        .chain(
            [
                "Cargo.toml",
                "Cargo.lock",
                "rust-toolchain.toml",
                "tests/lab.rs",
            ]
            .map(PathBuf::from),
        );
    let implementation: BTreeMap<_, _> = sources
        .map(|path| {
            assert!(path.symlink_metadata().unwrap().is_file());
            let digest = sha(&fs::read(&path).unwrap());
            (path, digest)
        })
        .collect();
    let record = json!({
        "version": plan.version, "lock_sha256": digest,
        "implementation_sha256": implementation, "cli_sha256": sha(&fs::read(CLI).unwrap()),
        "native": [
            {"reader":"ctx", "status":"unsupported", "reason":"unqualified input and query mapping"},
            {"reader":"Déjà Vu", "status":"unsupported", "reason":"unqualified replay and work accounting"}
        ]
    });
    save(out.join("preflight.json"), &record);
    (plan, hashes[GOLD].clone())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    file: String,
    mode: Mode,
    exit: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    failure: Option<String>,
}

impl Receipt {
    fn response(&self) -> Result<Response, &'static str> {
        if self.exit != Some(0) {
            return Err("child failed");
        }
        if !self.stderr.is_empty() {
            return Err("unexpected stderr");
        }
        let r: Response = serde_json::from_slice(&self.stdout).map_err(|_| "invalid response")?;
        if r.schema != 1
            || r.generation.len() != 64
            || !r.generation.bytes().all(|b| b.is_ascii_hexdigit())
            || serde_json::to_value(&r).unwrap()
                != serde_json::from_slice::<Value>(&self.stdout).unwrap()
            || (self.mode == Mode::Search) != (r.status == Status::Candidates)
            || (r.status == Status::Supported) != r.current.is_some()
            || (r.status == Status::Supported && (!r.complete || r.gap.is_some()))
            || (r.status == Status::Unknown && r.gap.is_none())
        {
            return Err("invalid schema or disposition");
        }
        if r.work.reads != 1 + r.evidence.len()
            || r.work.reads > 6
            || r.work.evidence_bytes != serde_json::to_vec(&r.evidence).unwrap().len()
            || r.work.evidence_bytes > 8192
        {
            return Err("invalid work");
        }
        let mut ids = BTreeSet::new();
        for c in &r.evidence {
            if !ids.insert(&c.event.id)
                || c.start != 0
                || c.end != c.event.text.len()
                || c.sha256 != sha(c.event.text.as_bytes())
            {
                return Err("invalid citation");
            }
        }
        Ok(r)
    }
}

fn capture(path: &Path, plan: &Schedule) {
    let mut raw = File::create_new(path).unwrap();
    for task in &plan.tasks {
        let q = &task.query;
        let (flag, value) = match &q.anchor {
            Anchor::Id(id) => ("--id", id),
            Anchor::Text(text) => ("--query", text),
        };
        for mode in plan.modes {
            let verb = match mode {
                Mode::Search => "search",
                Mode::Trace => "trace",
            };
            let output = File::open(&task.file).and_then(|input| {
                Command::new(CLI)
                    .env_clear()
                    .arg(verb)
                    .arg("--project")
                    .arg(&plan.project)
                    .arg("--scope")
                    .arg(&q.scope)
                    .arg("--valid-at")
                    .arg(q.valid_at.to_string())
                    .arg("--known-at")
                    .arg(q.known_at.to_string())
                    .arg("--max-reads")
                    .arg(plan.max_reads.to_string())
                    .arg("--max-bytes")
                    .arg(plan.max_bytes.to_string())
                    .arg(flag)
                    .arg(value)
                    .stdin(input)
                    .output()
            });
            let mut row = Receipt {
                file: task.file.clone(),
                mode,
                exit: None,
                stdout: vec![],
                stderr: vec![],
                failure: None,
            };
            match output {
                Ok(o) => {
                    row.exit = o.status.code();
                    row.stdout = o.stdout;
                    row.stderr = o.stderr;
                    row.failure = row.response().err().map(str::to_owned);
                }
                Err(e) => row.failure = Some(format!("I/O error: {:?}", e.kind())),
            }
            writeln!(raw, "{}", serde_json::to_string(&row).unwrap()).unwrap();
        }
    }
}

fn answer_key(plan: &Schedule, expected: &str) -> [Gold; 12] {
    let bytes = fs::read(GOLD).unwrap();
    assert_eq!(sha(&bytes), expected);
    let key: [Gold; 12] = serde_json::from_slice(&bytes).unwrap();
    for (task, gold) in plan.tasks.iter().zip(&key) {
        assert_eq!(task.file, format!("fixtures/{}.jsonl", gold.name));
        assert_eq!(plan.project, gold.project);
        assert_eq!(task.query, gold.query);
    }
    key
}

// Positional checks against the unique schedule reject omissions, duplicates and swaps.
fn receipts(path: &Path, plan: &Schedule) -> Vec<Receipt> {
    let rows: Vec<Receipt> = fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 24);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.file, plan.tasks[i / 2].file);
        assert_eq!(row.mode, plan.modes[i % 2]);
        assert_eq!(row.failure.is_some(), row.response().is_err());
    }
    rows
}

#[derive(Default, Debug, Serialize, PartialEq)]
struct Totals {
    attempts: usize,
    failed: usize,
    exact_cases: usize,
    exact_hits: usize,
    text_required: usize,
    hits_at_5: usize,
    full: usize,
    correct_dispositions: Option<usize>,
    reads: usize,
    evidence_bytes: usize,
    scanned: usize,
}

#[derive(Default, Serialize, PartialEq)]
struct Counts {
    search: Totals,
    trace: Totals,
}

fn score(row: &Receipt, gold: &Gold, t: &mut Totals) -> Value {
    t.attempts += 1;
    let response = row.response().ok();
    let r = response.as_ref();
    if let Some(reply) = r {
        t.reads += reply.work.reads;
        t.evidence_bytes += reply.work.evidence_bytes;
        t.scanned += reply.work.scanned;
    } else {
        t.failed += 1;
    }
    let ids: Vec<_> = r
        .into_iter()
        .flat_map(|reply| &reply.evidence)
        .map(|c| c.event.id.as_str())
        .collect();
    let full = r.is_some() && gold.required.iter().all(|id| ids.contains(&id.as_str()));
    t.full += usize::from(full);
    let (exact, hits) = match &gold.query.anchor {
        Anchor::Id(id) => {
            let hit = ids.first().copied() == Some(id.as_str());
            t.exact_cases += 1;
            t.exact_hits += usize::from(hit);
            (Some(hit), None)
        }
        Anchor::Text(_) => {
            let n = gold
                .required
                .iter()
                .filter(|id| ids.iter().take(5).any(|&found| found == id.as_str()))
                .count();
            t.text_required += gold.required.len();
            t.hits_at_5 += n;
            (None, Some(n))
        }
    };
    let correct = (row.mode == Mode::Trace).then(|| {
        let ok =
            r.is_some_and(|reply| reply.status == gold.status && reply.current == gold.current);
        *t.correct_dispositions.get_or_insert(0) += usize::from(ok);
        ok
    });
    json!({
        "file": row.file, "mode": row.mode, "sha256": sha(&serde_json::to_vec(row).unwrap()),
        "failure": row.failure, "ids": ids, "status": r.map(|v| v.status),
        "current": r.and_then(|v| v.current.as_ref()), "work": r.map(|v| &v.work),
        "exact": exact, "hits_at_5": hits, "full": full, "correct_disposition": correct
    })
}

// Start over from the observations. Count distinct citations against a set
// of obligations and derive work from evidence rather than the reported cost.
fn recount(row: &Receipt, gold: &Gold, t: &mut Totals) {
    t.attempts += 1;
    let required: BTreeSet<_> = gold.required.iter().collect();
    match gold.query.anchor {
        Anchor::Id(_) => t.exact_cases += 1,
        Anchor::Text(_) => t.text_required += required.len(),
    }
    if row.mode == Mode::Trace {
        t.correct_dispositions.get_or_insert(0);
    }
    if row.failure.is_some() {
        t.failed += 1;
        return;
    }
    let r: Response = serde_json::from_slice(&row.stdout).unwrap();
    t.reads += r.evidence.len() + 1;
    t.evidence_bytes += serde_json::to_vec(&r.evidence).unwrap().len();
    t.scanned += r.work.scanned;
    let found: BTreeSet<_> = r.evidence.iter().map(|c| &c.event.id).collect();
    t.full += usize::from(required.is_subset(&found));
    match &gold.query.anchor {
        Anchor::Id(id) => {
            if r.evidence.first().is_some_and(|c| c.event.id == *id) {
                t.exact_hits += 1;
            }
        }
        Anchor::Text(_) => {
            for citation in r.evidence.iter().take(5) {
                if required.contains(&citation.event.id) {
                    t.hits_at_5 += 1;
                }
            }
        }
    }
    if row.mode == Mode::Trace && (r.status, r.current) == (gold.status, gold.current.clone()) {
        *t.correct_dispositions.as_mut().unwrap() += 1;
    }
}

fn check_failure_accounting(text: &Gold) {
    let mut scored = Totals::default();
    let mut recounted = Totals::default();
    for exit in [2, 0] {
        let mut row = Receipt {
            file: "synthetic".into(),
            mode: Mode::Trace,
            exit: Some(exit),
            stdout: b"{".to_vec(),
            stderr: vec![],
            failure: None,
        };
        row.failure = Some(row.response().unwrap_err().into());
        score(&row, text, &mut scored);
        recount(&row, text, &mut recounted);
    }
    assert_eq!(
        scored,
        Totals {
            attempts: 2,
            failed: 2,
            text_required: 4,
            correct_dispositions: Some(0),
            ..Totals::default()
        }
    );
    assert_eq!(scored, recounted);
}

fn baseline(c: &Counts) -> bool {
    let s = &c.search;
    let t = &c.trace;
    [s, t].iter().all(|v| {
        (
            v.attempts,
            v.failed,
            v.exact_hits,
            v.exact_cases,
            v.text_required,
        ) == (12, 0, 7, 7, 12)
    }) && (
        s.hits_at_5,
        s.full,
        s.correct_dispositions,
        s.reads,
        s.evidence_bytes,
    ) == (5, 0, None, 34, 9461)
        && (
            t.hits_at_5,
            t.full,
            t.correct_dispositions,
            t.reads,
            t.evidence_bytes,
        ) == (12, 12, Some(12), 43, 13028)
}

#[test]
#[ignore = "requires a new external LAB_OUT directory"]
fn occurrences_v1() {
    let out = fresh_directory();
    let (plan, gold_hash) = preflight(&out);
    let raw = [1, 2].map(|i| out.join(format!("raw-{i}.jsonl")));
    let scores = [1, 2].map(|i| out.join(format!("scores-{i}.jsonl")));
    for path in &raw {
        capture(path, &plan);
    }
    let gold = answer_key(&plan, &gold_hash);
    check_failure_accounting(&gold[0]);
    let totals = [0, 1].map(|i| {
        let mut file = File::create_new(&scores[i]).unwrap();
        let mut counts = Counts::default();
        let rows = receipts(&raw[i], &plan);
        for (pair, key) in rows.as_chunks::<2>().0.iter().zip(&gold) {
            writeln!(file, "{}", score(&pair[0], key, &mut counts.search)).unwrap();
            writeln!(file, "{}", score(&pair[1], key, &mut counts.trace)).unwrap();
        }
        counts
    });
    let same = |paths: &[PathBuf; 2]| fs::read(&paths[0]).unwrap() == fs::read(&paths[1]).unwrap();
    let same_raw = same(&raw);
    let same_scores = same(&scores);
    let same_totals = totals[0] == totals[1];
    let independent = raw.map(|path| {
        let mut counts = Counts::default();
        for (i, row) in receipts(&path, &plan).iter().enumerate() {
            let t = match row.mode {
                Mode::Search => &mut counts.search,
                Mode::Trace => &mut counts.trace,
            };
            recount(row, &gold[i / 2], t);
        }
        counts
    });
    let agree = independent == totals;
    let matches = totals.iter().all(baseline);
    let summary = json!({
        "version": plan.version, "totals": totals, "recount": independent,
        "same_receipts": same_raw, "same_scores": same_scores, "same_totals": same_totals,
        "recount_matches": agree, "baseline_matches": matches
    });
    save(out.join("summary.json"), &summary);
    println!("{summary}");
    assert!(same_raw && same_scores && same_totals && agree && matches);
}
