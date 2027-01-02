# Fictional evidence contract

The data model in src/lib.rs and the twelve open cases in fixtures/ define the first experiment. The inputs are invented and do not model production credentials. Nothing in a transcript authenticates itself.

## Input and snapshots

Read one strict JSON Record per line from stdin. Event IDs identify immutable occurrences across the entire input. A (source, native, revision) triple identifies a single occurrence. Different sources may reuse a native ID. A new revision gets a new occurrence ID and explicit edges. Only an identical repeat is idempotent. Reject conflicting IDs, witnesses or triples atomically. Identifiers use 1 to 96 ASCII letters, digits, dots, colons, underscores or hyphens. Only an event scope may also be "*". Revision starts at one. Content must be nonempty. At most 16 cites per event. Unknown links mean incomplete evidence.

Snapshot::default().apply(batch: &[Record]) -> Result<(), Error> updates the snapshot in place. Canonical ordered state determines generation. Reordering or partitioning a successful replay gives the same result. An independent fictional witness binds an ID to actor, delivery and observation tick. A missing or future witness yields unknown actor and delivery. Display role never supplies proof. The caller must supply the complete authorized snapshot and its withdrawal history. Clock values are unsigned ticks.

The view selects exactly the requested project and its matching or wildcard scope at effective <= valid_at and seen <= known_at. Withdrawal is unconditional across time and replay. Hide every revision of the same source/native and every explicitly linked mirror. An accessible row with a hidden or missing dependency loses the link identifier and is blocked. Block affected predecessors of a withdrawn correction or supersession, even in historical queries. Unrelated scopes survive. Current access takes precedence over historical visibility. A changed generation invalidates previous handles. This in-memory contract provides logical suppression only.

## Queries

Binary oxi-agent-sessions search|trace --project NAME --scope NAME (--id ID | --query TEXT) [--valid-at N] [--known-at N] [--max-reads N] [--max-bytes N] [--generation HEX]. Default times are u64::MAX. Budget defaults are six reads and 8192 evidence bytes. Output one JSON Response with schema 1 on success (including gaps), or a schema 1 JSON error code and exit 2 on invalid input. Help and version are human-readable.

One lookup costs one read. Each materialized event citation costs another. Report scanned visible rows separately. Count bytes of the compact serialized evidence array, including brackets and commas. No cost-free retries or reads beyond the ceiling. Truncation or missing evidence cannot produce supported. For text rank by descending number of distinct matching lowercased whitespace terms, then ascending occurrence ID. Require a nonzero match. Collapse only verified mirrors. Exact lookup uses the supplied ID. Search emits ranked candidates without choosing a decision. For an ID lookup, trace starts from the resolved original and follows the complete applicable linked component in both directions, including contrary evidence. For a text lookup, trace partitions matching originals by connected component without materializing citations and ranks each matched component by whether it contains a visible original question, then descending distinct matched query terms across the component, then descending highest single-event distinct term score. Selection ignores whether a question is answered. If two or more question components tie for the top rank, trace fails closed before reading citations with `unknown`, `complete: false`, `gap: "ambiguous_match"`, one read and empty evidence. A unique winning question component starts from its highest-scoring matching original (tie-broken by ascending occurrence ID). If no matched component contains a question, trace starts from the first ranked text match. An ID lookup may target a mirror. Return at most one copy per verified family.

If the ranking is empty, search alone can recover one candidate for a single word of ASCII letters. Ignore surrounding whitespace in the query. Match a whole whitespace-delimited token containing the word followed by exactly one of `.`, `,`, `!` or `?`, ignoring ASCII case. Exactly one visible original must match. Repetitions in that original count once. Multiple originals leave the result at `no_match`. The usual citation and budget rules apply. This fallback cannot start a trace.

A supported reply needs a directly witnessed owner, a unique explicit question and no unresolved conflicting direct answers. Only a directly witnessed reply to the same question can correct an answer or supersede it within scope. A correction repairs the interpretation at the supplied effective time. Supersession changes the choice from its effective tick. Never infer an edge from ordering. A quote, tool, suggestion, commit, review, merge or display role cannot grant permission. Unsupported replies remain evidence. Multiple unretired direct replies or a cycle give conflict. Missing prerequisites, an ambiguous text match, no direct reply or a budget stop give unknown with a gap. Only supported has a current ID. Completeness describes available evidence, separate from decision authority.

## Fictional Codex import

Supply one uncompressed UTF-8 JSONL stream on stdin. Every line is a complete
named object ending in LF, including the last. No CR, blank lines, duplicate
keys or unlisted fields. Limits are 1 MiB per file, 65536 bytes per line
including LF, and 2048 lines including the header. All timestamps use a valid
UTC calendar date and time in `YYYY-MM-DDTHH:MM:SS.sssZ` form.

Each record contains `timestamp`, `ordinal`, `type` and `payload`. Ordinals
start at zero and increase by one. The header type is `session_meta`.
Its payload contains equal lowercase UUID strings `id` and `session_id`,
a creation `timestamp`, an absolute `cwd` starting with a slash, nonblank
strings `originator`, `cli_version` and `model_provider`, `source` set to
`cli`, `history_mode` set to `paginated` and `base_instructions` equal to
`{"text":""}`. The directory is never opened.

Follow with 1 to 2047 records of type `response_item`. Each payload has
`type` set to `message`, a `role`, a `content` array and an optional `id`.
If present, the ID must be unique within the file and contain 1 to 94
identifier characters. Explicit null is invalid. The array contains exactly
one object with `type` and `text`. A user message takes `input_text` and
an assistant message takes `output_text`. Preserve nonblank decoded text
up to 8192 UTF-8 bytes without trimming. Physical order takes precedence
over timestamp order.

All five options are required. Origin is a caller label of 1 to 12 ASCII
letters, digits or hyphens. Revision is a positive 32-bit unsigned integer.
Project and scope are identifiers without a wildcard. Tick is a 64-bit
unsigned integer used for both effective and seen time.

On success, stdout contains one event per message in input order. Each
event is a note with the supplied project, scope, revision and clock, the
original display role, no links and no witness. The following keys use
unpadded decimal integers and one-based line numbers counting the header.

| Field | Value |
| --- | --- |
| source | `codex:<origin>:<thread-uuid>` |
| native | `m:<message-id>` when provided, otherwise the local locator `l:<revision>:<line>` |
| id | `c:<origin>:<revision>:<file-sha256>:<line>` |

The lowercase digest covers the entire file including LF. Any byte change
changes all IDs in that file. Assign a new revision when the export changes.
A line locator cannot identify a message across revisions. The caller must
select the current export and supply any withdrawal history. A missing
message alone establishes no deletion.

The library call `codex::import_rollout` returns the records, file digest and
one location per message. Each location includes the original timestamp,
optional provider ID and half-open byte range of the entire JSON record
excluding LF, measured from file byte zero. Search citations still use
byte offsets in decoded message text.

Validation finishes before output. The CLI exits 0 on success. Exit 2
reports `invalid_options`, `invalid_input` or `limit` with empty stdout.
Exit 3 reports `io`. Errors use a schema-1 JSON object on stderr. Discard
partial output on write failure. Neither a digest nor a display role
establishes authority, origin or permission.

Pass `--profile unified` to `import-codex` (or `RolloutProfile::Unified` to
`codex::import_rollout_with_profile` and `codex::check_bytes_with_profile`,
or `"profile": "unified"` in the `verify-codex` and `bind-codex` headers) to
opt into the shared rollout parser while keeping `strict` as the default.
Under `unified`, every JSON object at every nesting level rejects duplicate
keys (including escaped keys). Line 1 `session_meta` requires lowercase
UUID `id` equal to `session_id`, an absolute `cwd` starting with `/`, an
optional `ordinal` equal to `0`, and a valid 20- or 24-character UTC
`timestamp`; extra metadata keys are permitted and `payload.timestamp`, if
present, must be a valid UTC timestamp. Body lines enforce the same
`ordinal` presence and sequential numbering (`index`), skip `turn_context`,
`event_msg`, `response_item` payloads of type `function_call`,
`function_call_output` or `reasoning`, and `developer` messages, and fail
closed on any other type or role. Accepted `user` and `assistant` messages
allow multi-part `content` arrays (joined with LF) and optional unique `id`
(explicit null invalid; 1 to 94 identifier characters for import, 1 to 128
for verification, with `l:<revision>:<line>` locating id-less messages in
unified byte verification). Single-file limits (1 MiB, 65536 bytes per line,
2048 lines, and 8192 bytes of decoded text for import) and framing rules are
unchanged; multi-part byte spans crossing a part boundary or escape fail as
`not_literal`.

`bind-codex` (and `codex::compose_structural_records`) attaches explicit
intra-rollout structural links (`kind`, `reply_to_line`, `cites_lines`,
`corrects_line`, `supersedes_line`) without adding authority. Stdin begins
with one schema-1 JSON header (at most 16 KiB excluding LF, no CR, no
duplicate keys, no unknown fields, optional `"profile"` rejecting explicit
null) followed by the unmodified rollout bytes; extra CLI arguments are
rejected. The caller must match `file_sha256` and each linked line's decoded
`content_sha256`; duplicate link lines, duplicate `cites_lines`, self-links,
non-message or skipped targets, and more than 16 cites fail closed. This
seam is strictly structural: it rejects `witness`, `actor`, `delivery` and
`witnessed_at` fields and emits only `Record::Event` lines with zero
`Record::Witness` generation. Every emitted event remains explicitly
unwitnessed and untrusted (`actor: unknown`, `delivery: unknown`,
`witnessed_at: null`) until an independent authorized external witness
stream separately supplies `Record::Witness` records to `Snapshot::apply`.

## Operational telemetry

Operational telemetry is opt-in and disabled by default. Without opting in,
stdout and stderr across all five subcommands remain byte-identical to the
default contract. Enabling telemetry leaves stdout byte-identical and writes
exactly one compact schema-1 JSON object followed by LF to stderr:

- `search` and `trace` accept `--emit-telemetry` and emit `QueryTelemetry` on
  exit `0` (including evidence gaps). On exit `2` errors, stderr stays empty.
- `import-codex` accepts `--emit-telemetry` and emits `ImportTelemetry` on
  exit `0`. On exit `2` errors, stderr contains only the existing JSON error.
- `verify-codex` accepts an optional boolean `"emit_telemetry"` field in its
  first-line JSON header (default `false`; explicit `null`, non-boolean values
  and duplicate keys fail as `invalid_header`) and emits `VerifyTelemetry` on
  exit `0` (`bytes_match`) and exit `1` (`unknown` gaps). On exit `2`, stderr
  stays empty.
- `bind-codex` accepts an optional boolean `"emit_telemetry"` field in its
  first-line JSON header (default `false`; explicit `null`, non-boolean values
  and duplicate keys fail as `invalid_input`) and emits `BindTelemetry` on
  exit `0`. On exit `2` errors, stderr contains only the existing JSON error.

If writing an opted-in telemetry line to stderr fails, the CLI exits with an
I/O failure (`3` for Codex subcommands, non-zero for `search` and `trace`).

Library callers can obtain the same structs directly via
`Snapshot::query_with_telemetry`, `codex::import_rollout_with_telemetry`,
`codex::check_bytes_with_telemetry` and
`codex::compose_structural_records_with_telemetry`. Every telemetry type
contains only closed numeric counters (`u8`, `usize`), booleans (`bool`) and
closed `snake_case` enums: zero freeform strings, zero raw queries or message
text, zero session, event or user identifiers, zero filesystem paths, zero
wall-clock timestamps and zero network or file I/O.
