# Occurrence retrieval v1

This opt-in check covers twelve public, invented histories in the Apache-2.0
repository. It compares two modes of the same CLI. It measures neither
elapsed time nor performance on real histories.

## Run offline

Use the pinned Rust toolchain with the locked dependencies already cached.
From the package root, choose a fresh absolute path under an existing
directory outside the checkout. The test creates the final directory and
refuses to reuse it, even after an interrupted run.

```sh
LAB_OUT=/tmp/occurrences-v1-01 cargo test --locked --offline --release --test lab -- --ignored --test-threads=1 --nocapture
```

## Procedure

1. Verify SHA-256 over the unmodified bytes of this protocol, `fixture.json`,
   all twelve JSON Lines files and the original `fixtures/gold.json` against
   `lock.json`. Paths start at the package root. Preflight only hashes the
   answer key. Record the lock digest, separate implementation and CLI
   digests, and native reader eligibility in `preflight.json`. The same
   input lock applies when checking a later implementation.
2. Capture two passes in order. For each task in array order, run search
   then trace, each in a fresh process with the indicated file on stdin.
   Pass project, scope, both clocks, both budgets and the ID or text query
   as explicit options. No retries or feedback between calls. Each
   `raw-1.jsonl` or `raw-2.jsonl` holds 24 ordered receipts with the file,
   mode, exit code, stdout and stderr bytes, and any failure. Preserve each
   attempt before proceeding. A launch error, unsuccessful exit, diagnostic
   on stderr or malformed schema 1 reply counts as a failed attempt.
3. After both captures, verify the key again, parse it and check the full
   query for each named task. Score each pass from disk. In `scores-1.jsonl`
   and `scores-2.jsonl`, retain the SHA-256 fingerprint of each compact raw
   receipt, ordered IDs, disposition, work, failures and earned credit.
   A failed attempt earns no credit, keeps all its denominators and has
   unreported work. A separate in-memory check exercises failure accounting
   without adding simulated observations to either pass.
4. Compare all ordered receipts, scores and totals across passes. Require
   exactly one row per scheduled file and mode in order. Reopen each raw
   file and independently recount coverage, dispositions, failures and work
   without using score rows or their totals. Save both counts and comparison
   results in `summary.json`. A missing, duplicate or failed attempt, a
   disagreement or a baseline mismatch fails the test. Keep partial output
   for diagnosis. Only a successful test establishes a complete run.

## Measures per pass

| Measure | Search | Trace |
| --- | ---: | ---: |
| First ID equals the supplied exact anchor | 7/7 | 7/7 |
| Required IDs among the first five citations on text tasks | 5/12 | 12/12 |
| Tasks containing every required ID anywhere in the evidence | 0/12 | 12/12 |
| Matching status and current ID, including null | inapplicable | 12/12 |
| Logical reads | 34 | 43 |
| Evidence bytes | 9461 | 13028 |

Pool the five text tasks and count each required ID once per task. Search
returns candidates only. The trace key has seven supported, three unknown
and two conflict outcomes. These cases allow one lookup plus one read per
citation, up to six reads. Count compact JSON evidence array bytes including
brackets and commas, up to 8192 per call. Track reported visible rows scanned
separately. Work totals cover successful observations only.

| Native reader | Eligibility | Reason |
| --- | --- | --- |
| ctx | unsupported | No native mapping of the fictional input and query contract has been qualified. |
| Déjà Vu | unsupported | No native replay and evidence accounting procedure has been qualified. |

Neither reader is invoked or assigned a score.
