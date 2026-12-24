//! qsv - bounded streaming CSV operations.
//!
//! Every command streams one record at a time through the byte-oriented reader
//! and writer, so an input is never held in memory. Count prints only once the
//! whole input has been read successfully; select and slice write each complete
//! record as soon as they read it, so a late failure keeps the output already
//! produced.
//!
//! Output is canonical: select and slice always encode with a comma and an LF,
//! whatever delimiter the input used.

mod cli;
mod count;
mod reader;
mod select;
mod slice;
mod writer;

use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::ExitCode;

use cli::Command;
use reader::{CsvReader, DEFAULT_DELIMITER};
use writer::CsvWriter;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match cli::parse(&args) {
        Ok(Command::Count(options)) => run_count(options),
        Ok(Command::Select(options)) => run_select(options),
        Ok(Command::Slice(options)) => run_slice(options),
        Ok(Command::Help(text)) => write_stdout(text),
        Ok(Command::Version) => write_stdout(&format!("{}\n", cli::VERSION)),
        Err(failure) => usage_failure(&failure),
    }
}

/// Streams the input through the reader and prints the record count.
fn run_count(options: cli::CountOptions) -> ExitCode {
    let delimiter = resolve_delimiter(options.delimiter, options.input.as_deref());
    let input = match open_input(options.input.as_deref()) {
        Ok(input) => input,
        Err(message) => return failure(message),
    };
    let mut reader = CsvReader::new(input).with_delimiter(delimiter);
    match count::count_records(&mut reader, options.no_headers, options.flexible) {
        Ok(records) => write_stdout(&format!("{records}\n")),
        Err(err) => failure(err),
    }
}

/// Streams the projected columns of the input, encoded canonically.
fn run_select(options: cli::SelectOptions) -> ExitCode {
    let selection = match select::Selection::parse(&options.selection) {
        Ok(selection) => selection,
        Err(select::ParseError::Grammar(reason)) => {
            return usage_failure(&cli::selection_failure(&options.selection, reason))
        }
        Err(select::ParseError::Semantic(err)) => return failure(err),
    };
    let delimiter = resolve_delimiter(options.delimiter, options.input.as_deref());
    let input = match open_input(options.input.as_deref()) {
        Ok(input) => input,
        Err(message) => return failure(message),
    };
    let mut reader = CsvReader::new(input).with_delimiter(delimiter);
    let stdout = io::stdout();
    let mut writer = CsvWriter::new(stdout.lock());
    let result = select::run(&mut reader, &mut writer, options.no_headers, &selection)
        .and_then(|()| writer.flush().map_err(select::Error::Write));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => failure(err),
    }
}

/// Streams the records the bounds keep, encoded canonically.
fn run_slice(options: cli::SliceOptions) -> ExitCode {
    let bounds = match slice::Bounds::new(
        options.start,
        options.end,
        options.len,
        options.index,
        options.invert,
    ) {
        Ok(bounds) => bounds,
        Err(err) => return failure(err),
    };
    let delimiter = resolve_delimiter(options.delimiter, options.input.as_deref());
    let input = match open_input(options.input.as_deref()) {
        Ok(input) => input,
        Err(message) => return failure(message),
    };
    let mut reader = CsvReader::new(input).with_delimiter(delimiter);
    let stdout = io::stdout();
    let mut writer = CsvWriter::new(stdout.lock());
    let result = slice::run(&mut reader, &mut writer, options.no_headers, bounds)
        .and_then(|()| writer.flush().map_err(slice::Error::Write));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => failure(err),
    }
}

/// Opens the input, reading standard input when the path is absent or "-".
fn open_input(input: Option<&Path>) -> Result<Box<dyn BufRead>, String> {
    match input {
        Some(path) if path.to_str() != Some("-") => match File::open(path) {
            Ok(file) => Ok(Box::new(BufReader::new(file))),
            Err(err) => Err(format!(
                "Error: Failed to read from file {}: {err}",
                path.display()
            )),
        },
        _ => Ok(Box::new(io::stdin().lock())),
    }
}

/// Uses the explicit input delimiter, or infers one from the input path.
fn resolve_delimiter(explicit: Option<u8>, input: Option<&Path>) -> u8 {
    explicit.unwrap_or_else(|| infer_delimiter(input))
}

/// Picks a delimiter from a lowercase file extension, defaulting to a comma.
fn infer_delimiter(input: Option<&Path>) -> u8 {
    match input
        .and_then(Path::extension)
        .and_then(|extension| extension.to_str())
    {
        Some("tsv") => b'\t',
        Some("ssv") => b';',
        _ => DEFAULT_DELIMITER,
    }
}

fn write_stdout(text: &str) -> ExitCode {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => failure(OutputError(err)),
    }
}

/// A failure to write standard output, spelled like the writer's.
struct OutputError(io::Error);

impl fmt::Display for OutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Failed to write standard output: {}", self.0)
    }
}

/// Reports a usage failure: the diagnostic, the usage line and the hint.
fn usage_failure(failure: &cli::UsageFailure) -> ExitCode {
    let stderr = io::stderr();
    let mut err = stderr.lock();
    let _ = write!(err, "{failure}");
    let _ = err.flush();
    ExitCode::from(2)
}

/// Reports a runtime or semantic failure as one line.
fn failure(message: impl fmt::Display) -> ExitCode {
    let stderr = io::stderr();
    let mut err = stderr.lock();
    let _ = writeln!(err, "{message}");
    ExitCode::from(1)
}
