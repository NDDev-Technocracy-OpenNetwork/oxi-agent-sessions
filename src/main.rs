use clap::{Parser, Subcommand, ValueEnum, error::ErrorKind};
use oxi_agent_sessions::codex::{ImportError, RolloutProfile};
use oxi_agent_sessions::{
    Anchor, Error, MAX_INPUT, MAX_LINE, MAX_RECORDS, Mode, QueryTelemetry, Record, Request,
    Response, Snapshot,
};
use serde::de::{IntoDeserializer, MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;
use std::io::{self, Read, Write};
use std::marker::PhantomData;
use std::process::ExitCode;

const VERIFY_CODEX: &str = "verify-codex";
const IMPORT_CODEX: &str = "import-codex";
const BIND_CODEX: &str = "bind-codex";
const MAX_HEADER_BYTES: usize = 16_384;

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

// Only an omitted key gets the default. A present value must be a plain string.
fn present_profile<'de, D: Deserializer<'de>>(input: D) -> Result<RolloutProfile, D::Error> {
    let raw = String::deserialize(input)?;
    RolloutProfile::deserialize(raw.into_deserializer())
}

// Only an omitted key gets the default. A present value must be a JSON boolean.
fn present_bool<'de, D: Deserializer<'de>>(input: D) -> Result<bool, D::Error> {
    bool::deserialize(input)
}

fn write_telemetry(telemetry: &impl Serialize) -> bool {
    let Ok(mut buf) = serde_json::to_vec(telemetry) else {
        return false;
    };
    buf.push(b'\n');
    let mut err = io::stderr().lock();
    err.write_all(&buf).is_ok() && err.flush().is_ok()
}

#[derive(Clone, Copy, Default, ValueEnum)]
enum ProfileArg {
    #[default]
    Strict,
    Unified,
}

impl From<ProfileArg> for RolloutProfile {
    fn from(value: ProfileArg) -> Self {
        match value {
            ProfileArg::Strict => Self::Strict,
            ProfileArg::Unified => Self::Unified,
        }
    }
}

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
    /// Attach explicit structural links to one fictional Codex rollout on stdin without witnesses.
    #[command(name = BIND_CODEX)]
    BindCodex,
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
    /// Write one compact schema-1 operational telemetry JSON line to stderr on success.
    #[arg(long)]
    emit_telemetry: bool,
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

fn execute(mode: Mode, options: Options) -> Result<(Response, Option<QueryTelemetry>), Error> {
    let emit_telemetry = options.emit_telemetry;
    let request = options.request(mode)?;
    let records = read_records(io::stdin().lock())?;
    let mut snapshot = Snapshot::default();
    snapshot.apply(&records)?;
    let (response, telemetry) = snapshot.query_with_telemetry(&request)?;
    Ok((response, emit_telemetry.then_some(telemetry)))
}

mod import {
    use super::{ProfileArg, write_telemetry};
    use oxi_agent_sessions::Record;
    use oxi_agent_sessions::codex::{
        ImportError, ImportOptions, MAX_FILE_BYTES, RolloutProfile, import_rollout_with_telemetry,
    };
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
        /// Rollout parser profile.
        #[arg(long, value_enum, default_value_t = ProfileArg::Strict)]
        profile: ProfileArg,
        /// Write one compact schema-1 operational telemetry JSON line to stderr on success.
        #[arg(long)]
        emit_telemetry: bool,
    }

    pub(super) fn stage(records: &[Record]) -> Result<Vec<u8>, ImportError> {
        // import_rollout already checks the replay and the compact JSONL limits.
        // Finish serialization before writing the first byte to stdout.
        let mut batch = Vec::new();
        for record in records {
            serde_json::to_writer(&mut batch, record).map_err(|_| ImportError::InvalidInput)?;
            batch.push(b'\n');
        }
        Ok(batch)
    }

    pub(super) fn report(code: u8, reason: &'static str) -> ExitCode {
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
        let emit_telemetry = args.emit_telemetry;
        let profile = RolloutProfile::from(args.profile);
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
        let (imported, telemetry) = import_rollout_with_telemetry(&bytes, &options, profile);
        let batch = match imported.and_then(|file| stage(&file.records)) {
            Ok(batch) => batch,
            Err(error) => return fail(error),
        };
        let mut out = io::stdout().lock();
        if out.write_all(&batch).is_err() || out.flush().is_err() {
            return report(3, "io");
        }
        drop(out);
        if emit_telemetry && !write_telemetry(&telemetry) {
            return ExitCode::from(3);
        }
        ExitCode::SUCCESS
    }
}

mod bind {
    use super::import::{fail, report, stage};
    use super::{MAX_HEADER_BYTES, Object, present_bool, present_profile, write_telemetry};
    use oxi_agent_sessions::codex::{
        BindTelemetry, ImportError, ImportOptions, MAX_FILE_BYTES, RolloutProfile, StructuralLink,
        compose_structural_records_with_telemetry, import_rollout_with_telemetry,
    };
    use serde::Deserialize;
    use std::io::{self, BufRead, Read, Write};
    use std::process::ExitCode;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct BindHeader {
        schema: u8,
        #[serde(default, deserialize_with = "present_profile")]
        profile: RolloutProfile,
        #[serde(default, deserialize_with = "present_bool")]
        emit_telemetry: bool,
        origin: String,
        revision: u32,
        project: String,
        scope: String,
        tick: u64,
        file_sha256: String,
        links: Vec<Object<StructuralLink>>,
    }

    enum BindError {
        Import(ImportError),
        Io,
    }

    fn read_header(input: &mut impl BufRead) -> Result<BindHeader, BindError> {
        let mut bytes = Vec::new();
        input
            .take(MAX_HEADER_BYTES as u64 + 1)
            .read_until(b'\n', &mut bytes)
            .map_err(|_| BindError::Io)?;
        if bytes.last() != Some(&b'\n') {
            return Err(if bytes.len() > MAX_HEADER_BYTES {
                BindError::Import(ImportError::Limit)
            } else {
                BindError::Import(ImportError::InvalidInput)
            });
        }
        bytes.pop();
        if bytes.contains(&b'\r') {
            return Err(BindError::Import(ImportError::InvalidInput));
        }
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| BindError::Import(ImportError::InvalidInput))?;
        let Object(header) = serde_json::from_str::<Object<BindHeader>>(text)
            .map_err(|_| BindError::Import(ImportError::InvalidInput))?;
        if header.schema != 1 {
            return Err(BindError::Import(ImportError::InvalidInput));
        }
        Ok(header)
    }

    fn execute(mut input: impl BufRead) -> Result<(Vec<u8>, Option<BindTelemetry>), BindError> {
        let header = read_header(&mut input)?;
        let emit_telemetry = header.emit_telemetry;
        let options = ImportOptions {
            origin: header.origin,
            revision: header.revision,
            project: header.project,
            scope: header.scope,
            tick: header.tick,
        };
        let links: Vec<StructuralLink> =
            header.links.into_iter().map(|Object(link)| link).collect();
        let mut bytes = Vec::new();
        input
            .take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| BindError::Io)?;
        let (imported, import_telemetry) =
            import_rollout_with_telemetry(&bytes, &options, header.profile);
        let imported = imported.map_err(BindError::Import)?;
        let (records, bind_telemetry) = compose_structural_records_with_telemetry(
            &imported,
            &header.file_sha256,
            &links,
            import_telemetry,
        );
        let records = records.map_err(BindError::Import)?;
        let batch = stage(&records).map_err(BindError::Import)?;
        Ok((batch, emit_telemetry.then_some(bind_telemetry)))
    }

    pub(super) fn run() -> ExitCode {
        let (batch, telemetry) = match execute(io::stdin().lock()) {
            Ok(result) => result,
            Err(BindError::Import(error)) => return fail(error),
            Err(BindError::Io) => return report(3, "io"),
        };
        let mut out = io::stdout().lock();
        if out.write_all(&batch).is_err() || out.flush().is_err() {
            return report(3, "io");
        }
        drop(out);
        if let Some(telemetry) = telemetry
            && !write_telemetry(&telemetry)
        {
            return ExitCode::from(3);
        }
        ExitCode::SUCCESS
    }
}

mod verify {
    use super::{MAX_HEADER_BYTES, Object, present_bool, present_profile, write_telemetry};
    use oxi_agent_sessions::codex::{
        Binding, Candidate, Gap, MAX_FILE_BYTES, Offsets, RolloutProfile, VerifyTelemetry,
        check_bytes_with_telemetry,
    };
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};
    use std::io::{self, BufRead, Read, Write};
    use std::num::NonZeroU64;
    use std::process::ExitCode;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Header {
        schema: u8,
        #[serde(default, deserialize_with = "present_profile")]
        profile: RolloutProfile,
        #[serde(default, deserialize_with = "present_bool")]
        emit_telemetry: bool,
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

    enum Failure {
        InvalidHeader,
        Io,
    }

    enum Outcome {
        Match(Offsets, Option<VerifyTelemetry>),
        Unknown(Gap, Option<VerifyTelemetry>),
        InvalidHeader,
        Io,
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

    fn check(mut input: impl BufRead) -> Outcome {
        let header = match read_header(&mut input) {
            Ok(header) => header,
            Err(Failure::InvalidHeader) => return Outcome::InvalidHeader,
            Err(Failure::Io) => return Outcome::Io,
        };
        let mut bytes = Vec::new();
        // Only a unique candidate has a payload. Leave the stream alone otherwise.
        if header.candidates.len() == 1
            && input
                .take(MAX_FILE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .is_err()
        {
            return Outcome::Io;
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
        let (result, telemetry) =
            check_bytes_with_telemetry(&header.binding, &candidates, header.profile);
        let telemetry = header.emit_telemetry.then_some(telemetry);
        match result {
            Ok(offsets) => Outcome::Match(offsets, telemetry),
            Err(gap) => Outcome::Unknown(gap, telemetry),
        }
    }

    fn unknown(reason: impl Serialize) -> Value {
        json!({"schema": 1, "status": "unknown", "reason": reason})
    }

    pub(super) fn run() -> ExitCode {
        let (code, response, telemetry) = match check(io::stdin().lock()) {
            Outcome::Match(offsets, telemetry) => (
                0,
                json!({
                    "schema": 1,
                    "status": "bytes_match",
                    "line": offsets.line,
                    "decoded": offsets.decoded,
                    "raw": offsets.raw,
                }),
                telemetry,
            ),
            Outcome::Unknown(gap, telemetry) => (1, unknown(gap), telemetry),
            Outcome::InvalidHeader => (2, unknown("invalid_header"), None),
            Outcome::Io => (3, unknown("io"), None),
        };
        let mut out = io::stdout().lock();
        if writeln!(out, "{response}").is_err() || out.flush().is_err() {
            return ExitCode::from(3);
        }
        drop(out);
        if let Some(telemetry) = telemetry
            && !write_telemetry(&telemetry)
        {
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
    let binding = command.as_ref().is_some_and(|arg| arg == BIND_CODEX);
    let extra_arg = args.next().is_some();
    let result = match Cli::try_parse() {
        _ if verifying && extra_arg => Err(Error::InvalidQuery),
        _ if binding && extra_arg => return import::fail(ImportError::InvalidOptions),
        Ok(cli) => match cli.command {
            Command::Search(options) => execute(Mode::Search, options),
            Command::Trace(options) => execute(Mode::Trace, options),
            Command::VerifyCodex => return verify::run(),
            Command::ImportCodex(options) => return import::run(options),
            Command::BindCodex => return bind::run(),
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
        Err(_) if binding => {
            return import::fail(ImportError::InvalidOptions);
        }
        Err(_) => Err(Error::InvalidQuery),
    };
    // Do not echo input, identifiers or parse errors on either stream.
    let mut out = io::stdout().lock();
    let (code, written, telemetry) = match result {
        Ok((response, telemetry)) => (
            ExitCode::SUCCESS,
            serde_json::to_writer(&mut out, &response),
            telemetry,
        ),
        Err(error) => (
            ExitCode::from(2),
            serde_json::to_writer(&mut out, &serde_json::json!({"schema":1,"error":error})),
            None,
        ),
    };
    if written.is_err() || writeln!(out).is_err() || out.flush().is_err() {
        return if verifying {
            ExitCode::from(3)
        } else {
            ExitCode::FAILURE
        };
    }
    drop(out);
    if let Some(telemetry) = telemetry
        && !write_telemetry(&telemetry)
    {
        return ExitCode::FAILURE;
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
