use clap::{Parser, Subcommand, error::ErrorKind};
use oxi_agent_sessions::{
    Anchor, Error, MAX_INPUT, MAX_LINE, MAX_RECORDS, Mode, Record, Request, Response, Snapshot,
};
use std::io::{self, Read, Write};
use std::process::ExitCode;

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

impl Command {
    fn request(self) -> Result<Request, Error> {
        let (mode, options) = match self {
            Self::Search(options) => (Mode::Search, options),
            Self::Trace(options) => (Mode::Trace, options),
        };
        let anchor = match (options.id, options.query) {
            (Some(id), None) => Anchor::Id(id),
            (None, Some(words)) => Anchor::Text(words),
            _ => return Err(Error::InvalidQuery),
        };
        Ok(Request {
            mode,
            anchor,
            project: options.project,
            scope: options.scope,
            valid_at: options.valid_at,
            known_at: options.known_at,
            max_reads: options.max_reads,
            max_bytes: options.max_bytes,
            expected_generation: options.generation,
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

fn execute(command: Command) -> Result<Response, Error> {
    let request = command.request()?;
    let records = read_records(io::stdin().lock())?;
    let mut snapshot = Snapshot::default();
    snapshot.apply(&records)?;
    snapshot.query(&request)
}

fn main() -> ExitCode {
    let result = match Cli::try_parse() {
        Ok(cli) => execute(cli.command),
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
