//! Run with `cargo test --test comparison -- --nocapture` for one JSON line
//! per pair and a summary. Only Snapshot::query is timed as query work.

mod fixtures;

use fixtures::{BYTES, Case, READS, cases};
use oxi_agent_sessions::{Anchor, Mode, Record, Request, Response, Snapshot};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const CAP: Duration = Duration::from_secs(10);

struct Run {
    result: Result<Response, String>,
    query_ns: u128,
}

fn measure(snapshot: &Arc<Snapshot>, request: Request) -> Run {
    let snapshot = Arc::clone(snapshot);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let start = Instant::now();
        let result = snapshot.query(&request);
        let elapsed = start.elapsed();
        let _ = tx.send(Run {
            result: result.map_err(|e| format!("{e:?}")),
            query_ns: elapsed.as_nanos(),
        });
    });
    match rx.recv_timeout(CAP) {
        Ok(run) if run.query_ns <= CAP.as_nanos() => run,
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("query thread failed"),
        _ => Run {
            result: Err("timeout".into()),
            query_ns: CAP.as_nanos(),
        },
    }
}

#[derive(Default, Serialize)]
struct Cost {
    queries: usize,
    query_ns: u128,
    reads: usize,
    evidence_bytes: usize,
    scanned: usize,
    unreported_work: usize,
}

impl Cost {
    fn add(&mut self, run: &Run) {
        self.queries += 1;
        self.query_ns += run.query_ns;
        if let Ok(response) = &run.result {
            self.reads += response.work.reads;
            self.evidence_bytes += response.work.evidence_bytes;
            self.scanned += response.work.scanned;
        } else {
            // API errors and timeouts have no Work. Never treat them as free hits.
            self.unreported_work += 1;
        }
    }
}

#[derive(Default)]
struct Summary {
    all: Cost,
    misses: Cost,
    text_cases: usize,
    text_full: usize,
    text_hits: usize,
    text_required: usize,
    text_recall_sum: f64,
    id_cases: usize,
    id_full: usize,
    id_found: usize,
    correct: Option<usize>,
}

impl Summary {
    fn observe(&mut self, case: &Case, mode: Mode, run: &Run) -> Value {
        self.all.add(run);
        let response = run.result.as_ref().ok();
        let ids: Vec<_> = response
            .iter()
            .flat_map(|r| &r.evidence)
            .map(|c| c.event.id.as_str())
            .collect();
        // Count each obligation once, including retired and opposing replies.
        let full = case.required.iter().all(|id| ids.contains(&id.as_str()));
        let mut row = json!({
            "ids": ids, "full": full, "query_ns": run.query_ns,
            "work": response.map(|r| &r.work), "status": response.map(|r| r.status),
            "current": response.and_then(|r| r.current.as_deref()),
        });
        if let Err(error) = &run.result {
            row["error"] = json!(error);
        }
        match &case.anchor {
            Anchor::Text(_) => {
                let hits = case
                    .required
                    .iter()
                    .filter(|id| ids.iter().take(5).any(|&hit| hit == id.as_str()))
                    .count();
                let recall = hits as f64 / case.required.len() as f64;
                row["recall_at_5"] = json!(recall);
                self.text_cases += 1;
                self.text_full += usize::from(full);
                self.text_hits += hits;
                self.text_required += case.required.len();
                self.text_recall_sum += recall;
            }
            Anchor::Id(id) => {
                let found = ids.first().copied() == Some(id.as_str());
                row["exact_hit"] = json!(found);
                self.id_cases += 1;
                self.id_full += usize::from(full);
                self.id_found += usize::from(found);
            }
        }
        let mut miss = !full;
        if mode == Mode::Trace {
            let correct =
                response.is_some_and(|r| r.status == case.status && r.current == case.current);
            *self.correct.get_or_insert(0) += usize::from(correct);
            row["correct_disposition"] = json!(correct);
            miss |= !correct;
        }
        if miss {
            self.misses.add(run);
        }
        row
    }

    fn totals(&self) -> Value {
        json!({
            "all": self.all, "misses": self.misses,
            "full": self.text_full + self.id_full, "correct_dispositions": self.correct,
            "text": {
                "cases": self.text_cases, "full": self.text_full,
                "hits_at_5": self.text_hits, "required": self.text_required,
                "pooled_recall_at_5": self.text_hits as f64 / self.text_required as f64,
                "mean_recall_at_5": self.text_recall_sum / self.text_cases as f64,
            },
            "id": {"cases": self.id_cases, "full": self.id_full, "exact_hits": self.id_found},
        })
    }
}

#[test]
fn equal_budget_search_vs_trace() {
    let mut search = Summary::default();
    let mut trace = Summary::default();
    let mut setup_ns = 0;
    let mut results = Vec::new();
    for (index, (case, input)) in cases().enumerate() {
        let setup = Instant::now();
        let batch: Vec<Record> = input
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        let mut snapshot = Snapshot::default();
        snapshot.apply(&batch).unwrap();
        let snapshot = Arc::new(snapshot);
        let elapsed = setup.elapsed().as_nanos();
        setup_ns += elapsed;

        // Alternate the first query. Neither mode gets a retry or a hint from the other.
        let run = |mode| measure(&snapshot, case.request(mode));
        let (before, after) = if index.is_multiple_of(2) {
            (run(Mode::Search), run(Mode::Trace))
        } else {
            let after = run(Mode::Trace);
            (run(Mode::Search), after)
        };
        println!(
            "{}",
            json!({
                "case": case.name, "required": case.required, "setup_ns": elapsed,
                "search": search.observe(&case, Mode::Search, &before),
                "trace": trace.observe(&case, Mode::Trace, &after),
            })
        );
        results.push((case, before, after));
    }
    println!(
        "{}",
        json!({
            "totals": results.len(), "setup_ns": setup_ns,
            "budget": {"reads": READS, "evidence_bytes": BYTES, "seconds": CAP.as_secs()},
            "search": search.totals(), "trace": trace.totals(),
        })
    );

    // Emit the complete comparison even when a retrieval or disposition regresses.
    for (case, before, after) in results {
        case.check(Mode::Search, &before.result.unwrap());
        case.check(Mode::Trace, &after.result.unwrap());
    }
}
