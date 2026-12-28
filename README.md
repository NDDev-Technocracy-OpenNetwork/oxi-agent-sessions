# oxi-agent-sessions

Recover an exchange and its later corrections from fictional JSON Lines. The Rust library and CLI run locally. They read only the records supplied by the caller. This experiment has no connectors, account access, background indexing or persistent store.

## Try it

With Rust and the locked dependencies available, compare two reads of the same input.

```sh
cargo build --locked
tool=target/debug/oxi-agent-sessions
"$tool" search --project glaze --scope kiln --query 'indigo rim finish' < fixtures/water.jsonl
"$tool" trace  --project glaze --scope kiln --query 'indigo rim finish' < fixtures/water.jsonl
```

The question mentions the finish. Neither answer repeats the search phrase. Search ranks the question and some related notes. Trace follows links from the top match and finds both replies. The later reply replaces the earlier one for the kiln.

```sh
"$tool" trace --project glaze --scope kiln --id a --known-at 4 < fixtures/clay.jsonl
"$tool" trace --project glaze --scope kiln --id a --known-at 4 < fixtures/wind.jsonl
```

The first command recovers the original answer at an earlier observation tick. In the second input the replacement has been withdrawn. Earlier visibility cannot reinstate the original as a supported choice.

## Read a result

- `candidates` are search hits. Only `supported` carries a current reply ID. Check the question, exact scope and supporting links before using it.
- `unknown` indicates an evidence gap. `conflict` identifies incompatible evidence. Neither authorizes an action. A missing match says nothing about records outside this input.
- Each citation includes the event, witness metadata, a half-open UTF-8 byte span and SHA-256 of the cited text. A digest checks bytes. It cannot prove identity.
- Supply a previous `generation` with `--generation` to reject a changed snapshot. A changed question, scope or time still needs a new query.
- Success returns one schema 1 JSON object. Invalid requests or input return a JSON error and exit 2. The CLI does not echo the offending input in errors.

## Trust and limits

Use invented data only. Anyone who can write a fixture can supply a witness. The library evaluates explicit fictional bindings, never authenticates a human and never decides real policy. The caller is responsible for isolating the input, supplying the full current withdrawal history and discarding obsolete responses. Logical suppression in one in-memory snapshot cannot erase a source, a previous export or a backup. Do not use this tool to filter an untrusted or confidential archive.

For the library, apply records to a mutable `Snapshot` and issue a `Request` against that snapshot. The [contract](CONTRACT.md) specifies identity, effective and observed time, scope, budgets and result semantics. Each CLI invocation reads one complete input of at most 8 MiB, 4096 records, 64 KiB per line and 8192 bytes per event text. The in-memory reference implementation scans visible records. It makes no large-corpus performance claim.

## Reproduce the comparison

```sh
sha256sum --check fixtures/SHA256SUMS
cargo fetch --locked
cargo fmt --check
cargo clippy --locked --offline --all-targets -- -D warnings
cargo test --locked --offline -- --nocapture
```

The open [answer key](fixtures/gold.json) is test input only. Search and trace receive the same scope, clocks, query and visible records. The cases include distractors, a misleading relay, a changed revision, an apparent cycle and a review that cannot prove consent. The trial measures retrieval and evidence coverage. It cannot establish fewer real interruptions or superiority over another tool.

Run `cargo test --locked --offline --test comparison -- --nocapture` for per-case JSON and totals. With six logical reads, 8192 evidence bytes and ten seconds per query, the open cases gave these results.

| Measure | Search | Trace |
| --- | ---: | ---: |
| Supplied anchors found | 7/7 | 7/7 |
| Required events in the first five results on text queries | 5/12 | 12/12 |
| Complete evidence sets | 0/12 | 12/12 |
| Logical reads | 34 | 43 |
| Serialized evidence bytes | 9461 | 13028 |

Trace matched seven supported replies, three unknowns and two conflicts. Search has no decision output. All cases require more than one record. In these examples the anchor alone cannot cover the answer, and the relevant replies use different words. Following links recovers them at the cost of nine extra reads and 3567 bytes. These are two modes of the same prototype. There is no native tool baseline here.

The harness times setup and queries separately. A read is a lookup or attempted citation, including an attempt rejected for size. The byte measure includes JSON array framing and excludes the surrounding response. The scan count describes visible input rows. Both modes build an in-memory view of the supplied snapshot, so read counts do not measure physical I/O or total CPU work. The fixtures are too small for reliable latency or capacity estimates.

## Acknowledgments

Thanks to the [ctx authors and contributors](https://github.com/ctxrs/ctx) (Apache-2.0) for their work on event citations and search accounting, and to [Vladislav Shulcz and the Déjà Vu contributors](https://github.com/vshulcz/deja-vu) (MIT) for discovery, lifecycle and replay ideas. [morluto and the REA contributors](https://github.com/morluto/rea) inspired the practice of recording what a fixture proves and which questions remain open. These projects are references. No source from them is included.

[Apache-2.0](LICENSE)
