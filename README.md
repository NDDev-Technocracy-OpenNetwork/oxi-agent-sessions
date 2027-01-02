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

## Import one fictional Codex rollout

`import-codex` reads one explicitly supplied text-only stream and writes ordinary
event records. For example, with a fictional file matching the
[import contract](CONTRACT.md#fictional-codex-import) and a fresh output path,
check the producer's exit status before searching.

```sh
"$tool" import-codex --origin west --revision 1 --project gallery --scope stage --tick 1 \
  < example-rollout.jsonl > notes.jsonl &&
"$tool" search --project gallery --scope stage --query 'paint samples' < notes.jsonl
```

This accepts a narrow [Codex rollout](https://github.com/openai/codex/blob/cc8ab2ea5654c15673ca3095fee461c88429a0c3/codex-rs/rollout/src/recorder.rs#L2317-L2357)
shape by default (`--profile strict`). Pass `--profile unified` (or
`codex::import_rollout_with_profile(..., RolloutProfile::Unified)`) to accept
shared Codex rollouts with optional sequential `ordinal`, extra `session_meta`
metadata keys, 20- or 24-character UTC timestamps, multi-part message content
arrays joined with LF, and safe bounded skipping of `turn_context`, `event_msg`,
`function_call`, `function_call_output`, `reasoning`, and `developer` rows while
enforcing identical file, line, text, framing and recursive duplicate-key limits.
Keep the original bytes to locate the cited record. The caller supplies the
origin, revision, project, scope and synthetic clock. Imported messages are
notes with no witnesses or inferred decisions.

## Attach explicit structural links (`bind-codex`)

Use `bind-codex` (or `codex::compose_structural_records`) when a caller already
has explicit intra-rollout structural links (`question`, `reply`, `reply_to_line`,
`cites_lines`, `corrects_line`, `supersedes_line`) verified against the file
SHA-256 and each linked line's decoded text SHA-256. The first stdin line is a
schema-1 JSON header (at most 16 KiB excluding LF) with optional `"profile"`
(`"strict"` by default, or `"unified"`), import options, `file_sha256` and
`links`, followed by the unmodified rollout bytes. No extra CLI arguments are
accepted.

`bind-codex` is strictly structural linkage only. It rejects `witness`, `actor`,
`delivery` and `witnessed_at` fields and emits only `Record::Event` lines with
zero `Record::Witness` records. Every bound event stays unwitnessed
(`actor: unknown`, `delivery: unknown`, `witnessed_at: null`) and cannot
self-authenticate a decision in `trace` until an independent external witness
stream supplies `Record::Witness` records to `Snapshot::apply`.

## Check a fictional Codex citation

Use `verify-codex` when you already have an independent reference to a passage. It checks the bytes of one file supplied on stdin. It never looks for sessions. For a library call, pass the expected binding and the complete set of candidates to `codex::check_bytes` (strict profile) or `codex::check_bytes_with_profile`. Add `"profile": "unified"` to the `verify-codex` JSON header to verify rollouts imported under `--profile unified` using the same shared parser, including multi-part message spans (spans crossing a part boundary or escape fail as `not_literal`). By default (`"profile"` omitted or `"strict"`), this command keeps its strict format.

The first line is a JSON header with the expected binding and the observed origin and revision for each candidate. Use an independent, trusted source for the binding. With exactly one candidate, append the unmodified JSONL file, including its final LF. File offsets start at zero just after the header LF.

Try this invented example. The expected span is the word `sundial` on line 2.

```sh
printf '%s\n' \
  '{"schema":1,"binding":{"origin":"north","session":"d2b4147e-4aef-4359-8fff-21dd3e95ded2","message":"exhibit-7","role":"user","revision":3,"line":2,"start":9,"end":16,"file_sha256":"212fb71573d8bc218f2ac7db535d2ca52559ace46da3d7b6303a5e81825487b7","content_sha256":"fbcd9d8f60d879c07962535c9e8a0375c7c7bb702f135aa2bd937cfce30f60c4","span_sha256":"4ea402528e0fa6dc7a2f30894e300cab3204e90573b34d0488e90bb2416662ac"},"candidates":[{"origin":"north","revision":3}]}' \
  '{"timestamp":"2025-04-01T09:30:00Z","type":"session_meta","payload":{"id":"d2b4147e-4aef-4359-8fff-21dd3e95ded2","session_id":"d2b4147e-4aef-4359-8fff-21dd3e95ded2","cwd":"/gallery"}}' \
  '{"timestamp":"2025-04-01T09:30:01Z","type":"response_item","payload":{"type":"message","id":"exhibit-7","role":"user","content":[{"type":"input_text","text":"Move the sundial."}]}}' | "$tool" verify-codex
```

The result reports `bytes_match`, line 2, decoded range `[9, 16)` and raw range `[351, 358)`. Both ranges count UTF-8 bytes and exclude the end. The three lowercase SHA-256 values cover the complete file, the decoded message text and the selected literal bytes. JSON escapes before the selection can shift the raw offset. A selection that crosses an escape cannot match literally.

This command accepts a narrow subset of the [Codex rollout format](https://github.com/vshulcz/deja-vu/blob/d4204000fd1ab2d0bbdf11fe07c547c7a32c7ed0/docs/registry/codex.md). Use the exact named fields shown above, matching session UUIDs, unique message IDs, UTC timestamps with seconds or milliseconds, and one text block per message (`user` with `input_text` or `assistant` with `output_text`). Limits are 16 KiB for the header excluding LF, 1 MiB for the file, 64 KiB per line including LF and 2048 records including session metadata.

Exit 0 means a byte match. Exit 1 means unknown, including missing or ambiguous candidates. Exit 2 indicates a bad invocation or header. Exit 3 indicates an I/O failure. A match proves only consistency with the supplied binding. The caller must independently establish provenance, check access and revalidate freshness and withdrawal before sharing a result. No identity, permission or decision follows from matching bytes.

## Operational telemetry

Operational telemetry is opt-in and off by default, keeping stdout and stderr byte-identical unless requested. Pass `--emit-telemetry` to `search`, `trace` or `import-codex`, or set `"emit_telemetry": true` in the first-line JSON header of `verify-codex` or `bind-codex`, to emit one compact schema-1 JSON line of closed counters and enums on stderr without changing stdout. Library callers can use `Snapshot::query_with_telemetry`, `codex::import_rollout_with_telemetry`, `codex::check_bytes_with_telemetry` and `codex::compose_structural_records_with_telemetry`. Telemetry structs carry no freeform strings, raw queries, message text, identifiers, paths or wall-clock timestamps.

## Trust and limits

Use invented data only. Anyone who can write a fixture can supply a witness. The library evaluates explicit fictional bindings, never authenticates a human and never decides real policy. The caller is responsible for isolating the input, supplying the full current withdrawal history and discarding obsolete responses. Logical suppression in one in-memory snapshot cannot erase a source, a previous export or a backup. Do not use this tool to filter an untrusted or confidential archive.

For the library, apply records to a mutable `Snapshot` and issue a `Request` against that snapshot. The [contract](CONTRACT.md) specifies identity, effective and observed time, scope, budgets and result semantics. Each search or trace invocation reads one complete input of at most 8 MiB, 4096 records, 64 KiB per line and 8192 bytes per event text. The in-memory reference implementation scans visible records. It makes no large-corpus performance claim.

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
