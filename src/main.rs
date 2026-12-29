use clap::{Parser, Subcommand, error::ErrorKind};
use oxi_agent_sessions::codex::ImportError;
use oxi_agent_sessions::{
    Anchor, Error, MAX_INPUT, MAX_LINE, MAX_RECORDS, Mode, Record, Request, Response, Snapshot,
};
use std::io::{self, Read, Write};
use std::process::ExitCode;

const VERIFY_CODEX: &str = "verify-codex";
const IMPORT_CODEX: &str = "import-codex";

#[derive(Parser)]
#[command(
    version,
    about = "Read a fictional evidence snapshot from JSON Lines on standard input"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Rank matches without interpreting them as a decision.
    Search(Options),
    /// Follow the best match to its question, replies and contrary evidence.
    Trace(Options),
    /// Compare fictional Codex bytes on stdin with a supplied reference.
    #[command(name = VERIFY_CODEX)]
    VerifyCodex,
    /// Convert one fictional Codex rollout on stdin to JSON Lines of note events.
    #[command(name = IMPORT_CODEX)]
    ImportCodex(import::Options),
}

#[derive(clap::Args)]
struct Options {
    #[arg(long)]
    project: String,
    #[arg(long)]
    scope: String,
    /// Exact occurrence ID.
    #[arg(long, required_unless_present = "query", conflicts_with = "query")]
    id: Option<String>,
    /// Words to match in visible text.
    #[arg(long, required_unless_present = "id")]
    query: Option<String>,
    /// Latest effective tick to include.
    #[arg(long, default_value_t = u64::MAX)]
    valid_at: u64,
    /// Latest observation tick to include.
    #[arg(long, default_value_t = u64::MAX)]
    known_at: u64,
    #[arg(long, default_value_t = 6)]
    max_reads: usize,
    #[arg(long, default_value_t = 8192)]
    max_bytes: usize,
    /// Refuse the query if the snapshot changed.
    #[arg(long)]
    generation: Option<String>,
}

impl Options {
    fn request(self, mode: Mode) -> Result<Request, Error> {
        let anchor = match (self.id, self.query) {
            (Some(id), None) => Anchor::Id(id),
            (None, Some(words)) => Anchor::Text(words),
            _ => return Err(Error::InvalidQuery),
        };
        Ok(Request {
            mode,
            anchor,
            project: self.project,
            scope: self.scope,
            valid_at: self.valid_at,
            known_at: self.known_at,
            max_reads: self.max_reads,
            max_bytes: self.max_bytes,
            expected_generation: self.generation,
        })
    }
}

fn read_records(input: impl Read) -> Result<Vec<Record>, Error> {
    let mut bytes = Vec::new();
    input
        .take(MAX_INPUT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::InvalidInput)?;
    if bytes.len() > MAX_INPUT {
        return Err(Error::Limit);
    }
    let data = std::str::from_utf8(&bytes).map_err(|_| Error::InvalidInput)?;
    let mut records = Vec::new();
    for line in data.lines() {
        if line.len() > MAX_LINE || records.len() == MAX_RECORDS {
            return Err(Error::Limit);
        }
        records.push(serde_json::from_str(line).map_err(|_| Error::InvalidInput)?);
    }
    if records.is_empty() {
        return Err(Error::InvalidInput);
    }
    Ok(records)
}

fn execute(mode: Mode, options: Options) -> Result<Response, Error> {
    let request = options.request(mode)?;
    let records = read_records(io::stdin().lock())?;
    let mut snapshot = Snapshot::default();
    snapshot.apply(&records)?;
    snapshot.query(&request)
}

mod import {
    use oxi_agent_sessions::Record;
    use oxi_agent_sessions::codex::{ImportError, ImportOptions, MAX_FILE_BYTES, import_rollout};
    use std::io::{self, Read, Write};
    use std::process::ExitCode;

    #[derive(clap::Args)]
    pub(super) struct Options {
        /// Origin label of 1 to 12 ASCII letters, digits or hyphens.
        #[arg(long, allow_hyphen_values = true)]
        origin: String,
        /// Positive revision of the supplied file.
        #[arg(long)]
        revision: u32,
        #[arg(long, allow_hyphen_values = true)]
        project: String,
        #[arg(long, allow_hyphen_values = true)]
        scope: String,
        /// Effective and observation tick for every event.
        #[arg(long)]
        tick: u64,
    }

    fn stage(records: &[Record]) -> Result<Vec<u8>, ImportError> {
        // import_rollout already checks the replay and the compact JSONL limits.
        // Finish serialization before writing the first byte to stdout.
        let mut batch = Vec::new();
        for record in records {
            serde_json::to_writer(&mut batch, record).map_err(|_| ImportError::InvalidInput)?;
            batch.push(b'\n');
        }
        Ok(batch)
    }

    fn report(code: u8, reason: &'static str) -> ExitCode {
        let mut err = io::stderr().lock();
        if writeln!(err, r#"{{"schema":1,"error":"{reason}"}}"#).is_err() || err.flush().is_err() {
            return ExitCode::from(3);
        }
        ExitCode::from(code)
    }

    pub(super) fn fail(error: ImportError) -> ExitCode {
        let reason = match error {
            ImportError::InvalidOptions => "invalid_options",
            ImportError::InvalidInput => "invalid_input",
            ImportError::Limit => "limit",
        };
        report(2, reason)
    }

    pub(super) fn run(args: Options) -> ExitCode {
        let options = ImportOptions {
            origin: args.origin,
            revision: args.revision,
            project: args.project,
            scope: args.scope,
            tick: args.tick,
        };
        let mut bytes = Vec::new();
        // Keep one extra byte so the importer can reject a file with a valid prefix.
        if io::stdin()
            .lock()
            .take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .is_err()
        {
            return report(3, "io");
        }
        let batch = match import_rollout(&bytes, &options).and_then(|file| stage(&file.records)) {
            Ok(batch) => batch,
            Err(error) => return fail(error),
        };
        let mut out = io::stdout().lock();
        if out.write_all(&batch).is_err() || out.flush().is_err() {
            return report(3, "io");
        }
        ExitCode::SUCCESS
    }
}

mod verify {
    use oxi_agent_sessions::codex::{
        Binding, Candidate, Gap, MAX_FILE_BYTES, Offsets, check_bytes,
    };
    use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
    use serde::{Deserialize, Deserializer, Serialize};
    use serde_json::{Value, json};
    use std::fmt;
    use std::io::{self, BufRead, Read, Write};
    use std::marker::PhantomData;
    use std::num::NonZeroU64;
    use std::process::ExitCode;

    const MAX_HEADER_BYTES: usize = 16_384;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Header {
        schema: u8,
        binding: Binding,
        candidates: Vec<Object<Source>>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Source {
        origin: String,
        revision: NonZeroU64,
    }

    impl Source {
        fn valid_origin(&self) -> bool {
            (1..=128).contains(&self.origin.len())
                && self
                    .origin
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
        }
    }

    // Require named fields and let Serde see each key, including duplicates.
    struct Object<T>(T);
    struct Fields<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
        type Value = Object<T>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON object")
        }

        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
            T::deserialize(MapAccessDeserializer::new(map)).map(Object)
        }
    }

    impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
        fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
            input.deserialize_map(Fields::<T>(PhantomData))
        }
    }

    enum Failure {
        InvalidHeader,
        Io,
        Unknown(Gap),
    }

    fn read_header(input: &mut impl BufRead) -> Result<Header, Failure> {
        let mut bytes = Vec::new();
        input
            .take(MAX_HEADER_BYTES as u64 + 1)
            .read_until(b'\n', &mut bytes)
            .map_err(|_| Failure::Io)?;
        if bytes.pop() != Some(b'\n') || bytes.contains(&b'\r') {
            return Err(Failure::InvalidHeader);
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| Failure::InvalidHeader)?;
        let Object(header) =
            serde_json::from_str::<Object<Header>>(text).map_err(|_| Failure::InvalidHeader)?;
        if header.schema != 1
            || header.binding.validate().is_err()
            || !header
                .candidates
                .iter()
                .all(|Object(source)| source.valid_origin())
        {
            return Err(Failure::InvalidHeader);
        }
        Ok(header)
    }

    fn check(mut input: impl BufRead) -> Result<Offsets, Failure> {
        let header = read_header(&mut input)?;
        let mut bytes = Vec::new();
        // Only a unique candidate has a payload. Leave the stream alone otherwise.
        if header.candidates.len() == 1 {
            input
                .take(MAX_FILE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| Failure::Io)?;
        }
        let candidates: Vec<_> = header
            .candidates
            .iter()
            .map(|Object(source)| Candidate {
                origin: &source.origin,
                revision: source.revision.get(),
                bytes: &bytes,
            })
            .collect();
        check_bytes(&header.binding, &candidates).map_err(Failure::Unknown)
    }

    fn unknown(reason: impl Serialize) -> Value {
        json!({"schema": 1, "status": "unknown", "reason": reason})
    }

    pub(super) fn run() -> ExitCode {
        let result = check(io::stdin().lock());
        let (code, response) = match result {
            Ok(offsets) => (
                0,
                json!({
                    "schema": 1,
                    "status": "bytes_match",
                    "line": offsets.line,
                    "decoded": offsets.decoded,
                    "raw": offsets.raw,
                }),
            ),
            Err(Failure::Unknown(gap)) => (1, unknown(gap)),
            Err(Failure::InvalidHeader) => (2, unknown("invalid_header")),
            Err(Failure::Io) => (3, unknown("io")),
        };
        let mut out = io::stdout().lock();
        if writeln!(out, "{response}").is_err() || out.flush().is_err() {
            return ExitCode::from(3);
        }
        ExitCode::from(code)
    }
}

fn main() -> ExitCode {
    // Even a trailing option terminator or help flag is an extra argument here.
    let mut args = std::env::args_os();
    let command = args.nth(1);
    let verifying = command.as_ref().is_some_and(|arg| arg == VERIFY_CODEX);
    let result = match Cli::try_parse() {
        _ if verifying && args.next().is_some() => Err(Error::InvalidQuery),
        Ok(cli) => match cli.command {
            Command::Search(options) => execute(Mode::Search, options),
            Command::Trace(options) => execute(Mode::Trace, options),
            Command::VerifyCodex => return verify::run(),
            Command::ImportCodex(options) => return import::run(options),
        },
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            return if error.print().is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
        Err(_) if command.as_ref().is_some_and(|arg| arg == IMPORT_CODEX) => {
            return import::fail(ImportError::InvalidOptions);
        }
        Err(_) => Err(Error::InvalidQuery),
    };
    // Do not echo input, identifiers or parse errors on either stream.
    let mut out = io::stdout().lock();
    let (code, written) = match result {
        Ok(response) => (
            ExitCode::SUCCESS,
            serde_json::to_writer(&mut out, &response),
        ),
        Err(error) => (
            ExitCode::from(2),
            serde_json::to_writer(&mut out, &serde_json::json!({"schema":1,"error":error})),
        ),
    };
    if written.is_err() || writeln!(out).is_err() || out.flush().is_err() {
        return if verifying {
            ExitCode::from(3)
        } else {
            ExitCode::FAILURE
        };
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_a_bad_tail_after_a_complete_record() {
        let first = r#"{"type":"withdraw","id":"first"}"#;
        for tail in [
            r#"{"type":"withdraw","id":"next""#,
            r#"{"type":"withdraw","id":"next","id":"other"}"#,
            r#"{"type":"withdraw","type":"event","id":"next"}"#,
            " ",
        ] {
            let batch = format!("{first}\n{tail}\n");
            assert_eq!(read_records(batch.as_bytes()), Err(Error::InvalidInput));
        }
    }

    #[test]
    fn bounds_apply_before_deserialization() {
        for len in [MAX_LINE + 1, MAX_INPUT + 1] {
            assert_eq!(
                read_records(io::repeat(b'x').take(len as u64)),
                Err(Error::Limit)
            );
        }
        assert_eq!(read_records(b"".as_slice()), Err(Error::InvalidInput));
        assert_eq!(read_records(&[0xff][..]), Err(Error::InvalidInput));
        let row = "{\"type\":\"withdraw\",\"id\":\"a\"}\r\n";
        assert_eq!(read_records(row.as_bytes()).unwrap().len(), 1);
        assert_eq!(
            read_records(row.repeat(MAX_RECORDS + 1).as_bytes()),
            Err(Error::Limit)
        );
    }
}
