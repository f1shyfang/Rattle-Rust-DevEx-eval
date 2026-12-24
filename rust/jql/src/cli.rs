//! CLI surface for the bounded jql rewrite.
//!
//! One binary serves two transports (a file and standard input) and three modes
//! (selection, validation and streaming), and every path through them is bounded
//! before it grows:
//!
//! | Bound | Where |
//! | --- | --- |
//! | 16 MiB input | whole-mode reads, and one line at a time when streaming |
//! | 16 KiB query | the query argument and a query file |
//! | 32 MiB output, framing included | one buffer per whole run, one per streamed line |
//! | 250 000 parsed nodes | one budget per whole unit, reset per streamed line |
//!
//! Both input bounds are inclusive: a whole input of exactly 16 MiB is read, and
//! so is a streamed line whose payload is exactly 16 MiB. A line's framing is
//! outside its payload cap, so LF, CRLF and a final line with no delimiter at all
//! all leave a capped payload a whole line, and every accumulated byte is
//! inspected once for that framing rather than once per read.
//!
//! Whole mode reads a clean sequence of documents and writes nothing until the
//! whole sequence has been parsed and every selection has rendered, so a late
//! malformed document can take priority over an earlier selection failure and
//! still leave standard output untouched; a unit that holds no value at all is a
//! failure, not an empty success. Streaming mode (standard input only) emits
//! each line's result as soon as it is known and stops at the first failure,
//! keeping whatever it already wrote.
//!
//! Validation reports on its own channel: a valid unit prints
//! `Valid JSON file or content` to standard output, an invalid one prints
//! `Invalid JSON file or content` to standard error and writes standard output
//! not at all.
//!
//! Exit status is 0 for success, 1 for a runtime failure and 2 for a usage
//! failure, which is also what the argument parser reports. A consumer that
//! closes standard output early has taken what it needs, so a broken pipe is a
//! completed run: status 0 and nothing on standard error. Every other write
//! failure, a full device included, is a runtime failure.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::json;
use crate::query::{self, Query, MAX_QUERY_BYTES};
use crate::render::{CappedBuf, Options};
use crate::select::{self, IdBudget};

/// Version text the tool reports, matching the original tool's version line.
pub const VERSION: &str = "jql 9.0.6";

/// Status for a completed run.
pub const EXIT_SUCCESS: u8 = 0;

/// Status for a runtime failure: unreadable input, malformed data, a failed
/// selection or an exhausted bound.
pub const EXIT_RUNTIME: u8 = 1;

/// Status for a usage failure, reported before any input is read.
pub const EXIT_USAGE: u8 = 2;

/// Usage line used when no specific option set drives the message.
pub const GENERIC_USAGE: &str = "jql [OPTIONS] [QUERY] [OPTIONAL_FILE]";

/// Wording for a document that could not be parsed.
pub const DESERIALIZE_FAILED: &str = "Failed to deserialize the JSON data";

/// Wording for a validated document that parsed.
pub const VALID: &str = "Valid JSON file or content";

/// Wording for a validated document that did not parse.
pub const INVALID: &str = "Invalid JSON file or content";

/// Wording for standard output that could not be written, before the platform's
/// own I/O error is appended.
pub const WRITE_FAILED: &str = "Failed to write standard output";

/// Largest input one whole-mode read, or one streamed line's payload, may hold.
pub const MAX_INPUT_BYTES: usize = crate::json::MAX_INPUT_BYTES;

/// Largest aggregate output one run may produce, framing included.
pub const MAX_OUTPUT_BYTES: usize = crate::render::OUTPUT_CAP;

/// The help text, printed by `-h` and by `--help`.
///
/// The original tool prints its compact usage sheet for both spellings, so the
/// long form reports the same sheet, byte for byte.
pub const HELP: &str = concat!(
    "jql - JSON Query Language - is a fast and simple command-line tool to manipulate JSON data.\n",
    "\n",
    "Usage: jql [OPTIONS] [QUERY] [OPTIONAL_FILE]\n",
    "\n",
    "Arguments:\n",
    "  [QUERY]          Query to apply to the JSON data\n",
    "  [OPTIONAL_FILE]  JSON file to use\n",
    "\n",
    "Options:\n",
    "  -i, --inline        Inline the JSON output\n",
    "  -q, --query <FILE>  Read the query from file\n",
    "  -r, --raw-string    Write to stdout without JSON double-quotes (string only)\n",
    "  -S, --sort-keys     Sort the keys of every object in the JSON output\n",
    "  -s, --stream        Read a stream of JSON data line by line\n",
    "  -v, --validate      Validate the JSON data\n",
    "  -h, --help          Print help (see more with '--help')\n",
    "  -V, --version       Print version\n",
);

/// How a run failed before reading any input.
fn input_limit_message() -> String {
    format!("Input is longer than {MAX_INPUT_BYTES} bytes")
}

fn output_limit_message() -> String {
    format!("Output is longer than {MAX_OUTPUT_BYTES} bytes")
}

fn file_read_message(path: &Path, error: &std::io::Error) -> String {
    format!(
        "Error: Failed to read from file {}\n\nCaused by:\n    {error}",
        path.display()
    )
}

/// How one write to standard output ended.
enum OutputEnd {
    /// Every byte was written and flushed.
    Written,
    /// The consumer closed the pipe, which completes the run cleanly.
    Closed,
    /// Any other write failure, carrying the platform's own error.
    Failed(std::io::Error),
}

/// Write and flush standard output, telling a closed pipe from a failure.
fn write_stdout(stdout: &mut dyn Write, bytes: &[u8]) -> OutputEnd {
    match stdout.write_all(bytes).and_then(|()| stdout.flush()) {
        Ok(()) => OutputEnd::Written,
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => OutputEnd::Closed,
        Err(error) => OutputEnd::Failed(error),
    }
}

/// Write one framed line to standard output.
fn write_stdout_line(stdout: &mut dyn Write, text: &str) -> OutputEnd {
    let mut line = String::with_capacity(text.len() + 1);
    line.push_str(text);
    line.push('\n');
    write_stdout(stdout, line.as_bytes())
}

/// Report an invalid unit on standard error, leaving standard output untouched.
fn invalid_unit(stderr: &mut dyn Write) -> u8 {
    let _ = writeln!(stderr, "{INVALID}");
    let _ = stderr.flush();
    EXIT_RUNTIME
}

/// The message a selection-path JSON failure reports.
///
/// Malformed JSON keeps the pinned deserialize wording. The three unsupported
/// number families add their own clause instead, so a number outside the integer
/// model is never mistaken for malformed JSON.
fn data_failure_message(error: &json::Error) -> String {
    match error.kind {
        json::ErrorKind::Unsupported(json::Unsupported::FractionOrExponent) => {
            format!("{DESERIALIZE_FAILED}: a fraction or an exponent is not an integer")
        }
        json::ErrorKind::Unsupported(json::Unsupported::NegativeZero) => {
            format!("{DESERIALIZE_FAILED}: -0 is not an integer")
        }
        json::ErrorKind::Unsupported(json::Unsupported::IntegerOutOfRange) => {
            format!("{DESERIALIZE_FAILED}: an integer past the i64 and u64 range")
        }
        _ => DESERIALIZE_FAILED.to_string(),
    }
}

/// One switch or value option the tool admits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    Inline,
    RawString,
    SortKeys,
    Stream,
    Query,
    Validate,
}

impl Flag {
    /// Every flag in declaration order, which is the order usage lines use.
    pub const ALL: [Flag; 6] = [
        Flag::Inline,
        Flag::RawString,
        Flag::SortKeys,
        Flag::Stream,
        Flag::Query,
        Flag::Validate,
    ];

    /// The long spelling, which is what diagnostics name.
    pub fn long(self) -> &'static str {
        match self {
            Flag::Inline => "--inline",
            Flag::RawString => "--raw-string",
            Flag::SortKeys => "--sort-keys",
            Flag::Stream => "--stream",
            Flag::Query => "--query",
            Flag::Validate => "--validate",
        }
    }

    /// The spelling a usage line and a diagnostic use, value name included.
    pub fn usage_form(self) -> &'static str {
        match self {
            Flag::Query => "--query <FILE>",
            other => other.long(),
        }
    }

    /// Whether the two flags cannot be requested together.
    ///
    /// Validation reports on one value and takes no query of its own, so it
    /// refuses the three flags that would change what is read or printed, while
    /// the raw string form and streaming stay compatible with it.
    pub fn conflicts_with(self, other: Flag) -> bool {
        fn incompatible(flag: Flag) -> bool {
            matches!(flag, Flag::Inline | Flag::SortKeys | Flag::Query)
        }
        (self == Flag::Validate && incompatible(other))
            || (other == Flag::Validate && incompatible(self))
    }

    fn bit(self) -> u8 {
        match self {
            Flag::Inline => 1,
            Flag::RawString => 2,
            Flag::SortKeys => 4,
            Flag::Stream => 8,
            Flag::Query => 16,
            Flag::Validate => 32,
        }
    }
}

/// The flags one invocation asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags(u8);

impl Flags {
    fn insert(&mut self, flag: Flag) {
        self.0 |= flag.bit();
    }

    /// Whether `flag` was requested.
    pub fn contains(self, flag: Flag) -> bool {
        self.0 & flag.bit() != 0
    }
}

/// Where the query text comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryRequest {
    /// The query argument itself.
    Inline(String),
    /// A file holding the query.
    File(PathBuf),
}

/// Where the JSON data comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataRequest {
    /// A file, named literally even when it is `-`.
    File(PathBuf),
    /// Standard input.
    Stdin,
}

/// A fully resolved invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub flags: Flags,
    /// `None` when `--validate` reports on the data without a query.
    pub query: Option<QueryRequest>,
    pub data: DataRequest,
}

/// What the argument scan produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parsed {
    /// `-h`: the summary help.
    Help,
    /// `--help`: the same compact sheet `-h` prints.
    LongHelp,
    /// `--version` or `-V`.
    Version,
    /// A resolved invocation.
    Run(Request),
}

/// A usage failure, in the original tool's conventional clap-style form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageError {
    pub message: String,
    /// The usage line to show, when the failure names one.
    pub usage: Option<String>,
    /// The end-of-options tip, shown when an unexpected option spelling could
    /// have been passed as a value.
    pub tip: Option<String>,
}

impl UsageError {
    fn new(message: String, usage: Option<String>) -> Self {
        Self {
            message,
            usage,
            tip: None,
        }
    }

    /// The same failure, carrying an end-of-options tip.
    fn with_tip(mut self, tip: String) -> Self {
        self.tip = Some(tip);
        self
    }

    /// The complete diagnostic: message, optional tip, optional usage line and
    /// the trailer.
    pub fn render(&self) -> String {
        let mut text = format!("error: {}\n\n", self.message);
        if let Some(tip) = &self.tip {
            text.push_str(&format!("  tip: {tip}\n\n"));
        }
        if let Some(usage) = &self.usage {
            text.push_str(&format!("Usage: {usage}\n\n"));
        }
        text.push_str("For more information, try '--help'.\n");
        text
    }
}

/// An unexpected positional value.
fn unexpected_argument(argument: &str) -> UsageError {
    UsageError::new(
        format!("unexpected argument '{argument}' found"),
        Some(GENERIC_USAGE.to_string()),
    )
}

/// An unexpected option spelling: `--` can still pass it as a value, so the
/// diagnostic says so, which is the original tool's only addition to it.
fn unexpected_option(argument: &str) -> UsageError {
    unexpected_argument(argument)
        .with_tip(format!("to pass '{argument}' as a value, use '-- {argument}'"))
}

fn repeated(flag: Flag) -> UsageError {
    UsageError::new(
        format!(
            "the argument '{}' cannot be used multiple times",
            flag.usage_form()
        ),
        Some(GENERIC_USAGE.to_string()),
    )
}

/// An attached value on a switch: the usage line names that switch alone.
fn unexpected_value(flag: Flag, value: &str) -> UsageError {
    UsageError::new(
        format!(
            "unexpected value '{value}' for '{}' found; no more were expected",
            flag.long()
        ),
        Some(usage_with(&[flag], false)),
    )
}

fn missing_value(flag: Flag) -> UsageError {
    UsageError::new(
        format!(
            "a value is required for '{}' but none was supplied",
            flag.usage_form()
        ),
        None,
    )
}

fn missing_query(active: &[Flag]) -> UsageError {
    UsageError::new(
        "the following required arguments were not provided:\n  <QUERY>".to_string(),
        Some(usage_with(active, true)),
    )
}

/// A usage line naming the active flags, in declaration order.
fn usage_with(active: &[Flag], required_query: bool) -> String {
    let mut usage = String::from("jql");
    for flag in Flag::ALL {
        if active.contains(&flag) {
            usage.push(' ');
            usage.push_str(flag.usage_form());
        }
    }
    usage.push_str(if required_query {
        " <QUERY> [OPTIONAL_FILE]"
    } else {
        " [QUERY] [OPTIONAL_FILE]"
    });
    usage
}

/// A conflict's usage line: the first option drives it, and every active flag
/// that does not conflict with it stays in place.
///
/// A positional argument already on the command line makes the query slot print
/// as required, `<QUERY>`, which is how the original tool's usage printer renders
/// it; with no positional at all the slot stays optional, `[QUERY]`.
fn conflict_usage(active: &[Flag], first: Flag, required_query: bool) -> String {
    let mut usage = String::from("jql ");
    usage.push_str(first.usage_form());
    for flag in Flag::ALL {
        if flag == first || !active.contains(&flag) || flag.conflicts_with(first) {
            continue;
        }
        usage.push(' ');
        usage.push_str(flag.usage_form());
    }
    usage.push_str(if required_query {
        " <QUERY> [OPTIONAL_FILE]"
    } else {
        " [QUERY] [OPTIONAL_FILE]"
    });
    usage
}

/// The first conflicting pair in activation order, so the option that came
/// first drives the wording.
fn first_conflict(active: &[Flag]) -> Option<(Flag, Flag)> {
    for (position, first) in active.iter().enumerate() {
        for second in &active[position + 1..] {
            if first.conflicts_with(*second) {
                return Some((*first, *second));
            }
        }
    }
    None
}

/// Parse the command line.
pub fn parse_arguments(arguments: &[String]) -> Result<Parsed, UsageError> {
    let mut flags = Flags::default();
    let mut active: Vec<Flag> = Vec::new();
    let mut positionals: Vec<String> = Vec::new();
    let mut query_file: Option<String> = None;
    let mut literal = false;
    let mut index = 0;

    while index < arguments.len() {
        let token = arguments[index].as_str();
        index += 1;
        if literal {
            positionals.push(token.to_string());
            continue;
        }
        if token == "--" {
            literal = true;
            continue;
        }
        if let Some(long) = token.strip_prefix("--") {
            let (name, attached) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            match name {
                "help" => return Ok(Parsed::LongHelp),
                "version" => return Ok(Parsed::Version),
                "query" => {
                    let value = match attached {
                        // `--query=` names a value and supplies nothing, so it
                        // is a missing value rather than the next argument.
                        Some("") => return Err(missing_value(Flag::Query)),
                        Some(value) => value.to_string(),
                        None => take_value(arguments, &mut index)?,
                    };
                    if flags.contains(Flag::Query) {
                        return Err(repeated(Flag::Query));
                    }
                    flags.insert(Flag::Query);
                    active.push(Flag::Query);
                    query_file = Some(value);
                }
                _ => {
                    let flag = match name {
                        "inline" => Flag::Inline,
                        "raw-string" => Flag::RawString,
                        "sort-keys" => Flag::SortKeys,
                        "stream" => Flag::Stream,
                        "validate" => Flag::Validate,
                        _ => return Err(unexpected_option(&format!("--{name}"))),
                    };
                    if let Some(value) = attached {
                        return Err(unexpected_value(flag, value));
                    }
                    if flags.contains(flag) {
                        return Err(repeated(flag));
                    }
                    flags.insert(flag);
                    active.push(flag);
                }
            }
            continue;
        }
        if token.len() > 1 && token.starts_with('-') {
            let bundle: Vec<char> = token.chars().skip(1).collect();
            let mut at = 0;
            while at < bundle.len() {
                let short = bundle[at];
                at += 1;
                let flag = match short {
                    'h' => return Ok(Parsed::Help),
                    'V' => return Ok(Parsed::Version),
                    'q' => {
                        // The rest of the bundle is the value when present.
                        let rest: String = bundle[at..].iter().collect();
                        let value = if rest.is_empty() {
                            take_value(arguments, &mut index)?
                        } else {
                            rest.strip_prefix('=').unwrap_or(&rest).to_string()
                        };
                        if value.is_empty() {
                            return Err(missing_value(Flag::Query));
                        }
                        if flags.contains(Flag::Query) {
                            return Err(repeated(Flag::Query));
                        }
                        flags.insert(Flag::Query);
                        active.push(Flag::Query);
                        query_file = Some(value);
                        break;
                    }
                    'i' => Flag::Inline,
                    'r' => Flag::RawString,
                    'S' => Flag::SortKeys,
                    's' => Flag::Stream,
                    'v' => Flag::Validate,
                    other => return Err(unexpected_option(&format!("-{other}"))),
                };
                if flags.contains(flag) {
                    return Err(repeated(flag));
                }
                flags.insert(flag);
                active.push(flag);
            }
            continue;
        }
        positionals.push(token.to_string());
    }

    // Conflicts are reported for the first pair, so the option that came first
    // drives both the wording and the usage line.
    if let Some((first, second)) = first_conflict(&active) {
        return Err(UsageError::new(
            format!(
                "the argument '{}' cannot be used with '{}'",
                first.usage_form(),
                second.usage_form()
            ),
            Some(conflict_usage(&active, first, !positionals.is_empty())),
        ));
    }

    // A query file and validation both read one data file from a lone
    // positional, so two positionals are an error of their own.
    let lone_data = flags.contains(Flag::Query) || flags.contains(Flag::Validate);
    if lone_data && positionals.len() > 1 {
        return Err(UsageError::new(
            format!(
                "'{}' and '{}' were both provided, but only one file is read with --validate or --query",
                positionals[0], positionals[1]
            ),
            Some(GENERIC_USAGE.to_string()),
        ));
    }
    if !lone_data && positionals.len() > 2 {
        return Err(unexpected_argument(&positionals[2]));
    }

    let query = if flags.contains(Flag::Validate) {
        None
    } else if let Some(path) = query_file {
        Some(QueryRequest::File(PathBuf::from(path)))
    } else {
        match positionals.first() {
            Some(text) => Some(QueryRequest::Inline(text.clone())),
            None => return Err(missing_query(&active)),
        }
    };

    // A second positional is always a data file, and so is the lone one under
    // `--query` or `--validate`. No flag reads JSON text off the command line.
    let data_positional = if lone_data {
        positionals.first().cloned()
    } else {
        positionals.get(1).cloned()
    };
    let data = match data_positional {
        Some(value) => DataRequest::File(PathBuf::from(value)),
        None => DataRequest::Stdin,
    };

    Ok(Parsed::Run(Request {
        flags,
        query,
        data,
    }))
}

/// Take the next argument as an option value, unless it is missing or looks
/// like another option.
fn take_value(arguments: &[String], index: &mut usize) -> Result<String, UsageError> {
    match arguments.get(*index) {
        Some(next) if !(next.len() > 1 && next.starts_with('-')) => {
            *index += 1;
            Ok(next.clone())
        }
        _ => Err(missing_value(Flag::Query)),
    }
}

/// Run one invocation, returning its exit status.
pub fn run(
    arguments: impl IntoIterator<Item = OsString>,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let mut texts = Vec::new();
    for argument in arguments {
        // Every transport is checked for strict UTF-8, argv included.
        match argument.into_string() {
            Ok(text) => texts.push(text),
            Err(_) => {
                return usage_failure(
                    stderr,
                    &UsageError::new(
                        "invalid UTF-8 in a command line argument".to_string(),
                        Some(GENERIC_USAGE.to_string()),
                    ),
                );
            }
        }
    }
    let parsed = match parse_arguments(&texts) {
        Ok(parsed) => parsed,
        Err(error) => return usage_failure(stderr, &error),
    };
    match parsed {
        // Both help spellings print the one compact usage sheet.
        Parsed::Help | Parsed::LongHelp => match write_stdout(stdout, HELP.as_bytes()) {
            OutputEnd::Failed(error) => write_failure(stderr, &error),
            OutputEnd::Written | OutputEnd::Closed => EXIT_SUCCESS,
        },
        Parsed::Version => match write_stdout_line(stdout, VERSION) {
            OutputEnd::Failed(error) => write_failure(stderr, &error),
            OutputEnd::Written | OutputEnd::Closed => EXIT_SUCCESS,
        },
        Parsed::Run(request) => execute(request, stdin, stdout, stderr),
    }
}

fn usage_failure(stderr: &mut dyn Write, error: &UsageError) -> u8 {
    let _ = stderr.write_all(error.render().as_bytes());
    let _ = stderr.flush();
    EXIT_USAGE
}

fn failure(stderr: &mut dyn Write, message: &str) -> u8 {
    let _ = writeln!(stderr, "{message}");
    let _ = stderr.flush();
    EXIT_RUNTIME
}

/// Report a failed write to standard output, naming the platform's own error.
fn write_failure(stderr: &mut dyn Write, error: &std::io::Error) -> u8 {
    failure(stderr, &format!("{WRITE_FAILED}: {error}"))
}

fn execute(
    request: Request,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let query_text = match request.query.as_ref() {
        Some(QueryRequest::Inline(text)) => text.clone(),
        Some(QueryRequest::File(path)) => match read_query_file(path) {
            Ok(text) => text,
            Err(message) => return failure(stderr, &message),
        },
        None => String::new(),
    };

    // A file always uses whole mode, and so does anything but standard input.
    let streaming =
        request.flags.contains(Flag::Stream) && matches!(request.data, DataRequest::Stdin);

    let mut parsed_query: Option<Query<'_>> = None;
    let mut deferred_query_error: Option<String> = None;
    if request.query.is_some() {
        match query::parse(&query_text) {
            Ok(parsed) => parsed_query = Some(parsed),
            Err(error) => {
                let message = error.describe(&query_text);
                if streaming {
                    // With no input at all an unusable query is not a failure;
                    // the first line decides.
                    deferred_query_error = Some(message);
                } else {
                    return failure(stderr, &message);
                }
            }
        }
    }

    if request.flags.contains(Flag::Validate) {
        return if streaming {
            validate_stream(stdin, stdout, stderr)
        } else {
            validate_whole(&request.data, stdin, stdout, stderr)
        };
    }

    // `--inline` asks for the compact form, and it wins over `--raw-string`: a
    // root string then renders structurally instead of as raw text.
    let options = if request.flags.contains(Flag::Inline) {
        Options::COMPACT
    } else {
        Options::PRETTY
    };
    let options = if request.flags.contains(Flag::SortKeys) {
        options.sorted()
    } else {
        options
    };
    let raw = request.flags.contains(Flag::RawString) && !request.flags.contains(Flag::Inline);

    if streaming {
        return select_stream(
            stdin,
            stdout,
            stderr,
            parsed_query.as_ref(),
            deferred_query_error.as_deref(),
            options,
            raw,
        );
    }

    let query = match parsed_query.as_ref() {
        Some(query) => query,
        None => {
            return failure(
                stderr,
                deferred_query_error
                    .as_deref()
                    .unwrap_or("Query is empty"),
            );
        }
    };
    select_whole(&request.data, stdin, stdout, stderr, query, options, raw)
}

/// Validate one whole input: exactly one admitted value, or a verdict.
fn validate_whole(
    data: &DataRequest,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let input = match load_data(data, stdin) {
        Ok(input) => input,
        Err(error) => return failure(stderr, &error.message()),
    };
    match json::parse(&input) {
        // A valid unit reports on standard output and writes no error.
        Ok(_) => match write_stdout_line(stdout, VALID) {
            OutputEnd::Failed(error) => write_failure(stderr, &error),
            OutputEnd::Written | OutputEnd::Closed => EXIT_SUCCESS,
        },
        // An invalid unit reports on standard error, never on standard output.
        Err(_) => invalid_unit(stderr),
    }
}

/// Validate one value per physical line, keeping the verdicts of the lines that
/// passed before the first failure.
fn validate_stream(stdin: &mut dyn Read, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    let mut lines = LineSource::new(stdin, MAX_INPUT_BYTES);
    let mut line = Vec::new();
    loop {
        match lines.next_line(&mut line) {
            Ok(true) => {}
            Ok(false) => return EXIT_SUCCESS,
            Err(LineError::Limit) => return failure(stderr, &input_limit_message()),
            Err(LineError::Io) => {
                return failure(stderr, "Failed to read from standard input");
            }
        }
        if json::parse(&line).is_err() {
            return invalid_unit(stderr);
        }
        // Per-line policy: stop on an output failure and treat a closed pipe as
        // the consumer being done.
        match write_stdout_line(stdout, VALID) {
            OutputEnd::Written => {}
            OutputEnd::Closed => return EXIT_SUCCESS,
            OutputEnd::Failed(error) => return write_failure(stderr, &error),
        }
    }
}

/// Select from one whole input: a clean sequence of documents in, one framed
/// result per document out, and no output at all when anything fails.
fn select_whole(
    data: &DataRequest,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    query: &Query<'_>,
    options: Options,
    raw: bool,
) -> u8 {
    let input = match load_data(data, stdin) {
        Ok(input) => input,
        Err(error) => return failure(stderr, &error.message()),
    };

    // The whole unit is parsed before any selection runs. One pass validates the
    // bytes once, one budget covers every document in the unit (duplicate and
    // discarded values included), and a document that cannot be parsed anywhere
    // in the sequence wins over a selection failure earlier in it.
    let documents = match json::parse_sequence(&input) {
        Ok(documents) => documents,
        Err(error) => return failure(stderr, &data_failure_message(&error)),
    };
    if documents.is_empty() {
        // A whole-mode unit holds at least one value: empty input and
        // whitespace alone are a failed deserialize, not an empty success.
        return failure(stderr, DESERIALIZE_FAILED);
    }

    let mut output = CappedBuf::new();
    for document in &documents {
        let mut ids = IdBudget::new();
        let selection = match select::select(document, query, &mut ids) {
            Ok(selection) => selection,
            // Nothing has been written yet, so the first failure reports and
            // the rendered result of the earlier documents is dropped.
            Err(error) => return failure(stderr, &error.message()),
        };
        if select::render_selection(&selection, options, raw, &mut output).is_err()
            || output.frame().is_err()
        {
            return failure(stderr, &output_limit_message());
        }
    }
    match write_stdout(stdout, output.as_bytes()) {
        OutputEnd::Failed(error) => write_failure(stderr, &error),
        OutputEnd::Written | OutputEnd::Closed => EXIT_SUCCESS,
    }
}

/// Select one value per physical line, emitting each result before the next
/// line is read.
fn select_stream(
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    query: Option<&Query<'_>>,
    query_error: Option<&str>,
    options: Options,
    raw: bool,
) -> u8 {
    let mut lines = LineSource::new(stdin, MAX_INPUT_BYTES);
    let mut line = Vec::new();
    loop {
        match lines.next_line(&mut line) {
            Ok(true) => {}
            Ok(false) => return EXIT_SUCCESS,
            Err(LineError::Limit) => return failure(stderr, &input_limit_message()),
            Err(LineError::Io) => {
                return failure(stderr, "Failed to read from standard input");
            }
        }
        // A query that cannot be used is reported before this line's data is
        // examined, so it can never be mistaken for malformed JSON.
        if let Some(message) = query_error {
            return failure(stderr, message);
        }
        let query = match query {
            Some(query) => query,
            None => return failure(stderr, "Query is empty"),
        };
        let value = match json::parse(&line) {
            Ok(value) => value,
            Err(error) => return failure(stderr, &data_failure_message(&error)),
        };
        let mut ids = IdBudget::new();
        let selection = match select::select(&value, query, &mut ids) {
            Ok(selection) => selection,
            Err(error) => return failure(stderr, &error.message()),
        };
        let mut buffer = CappedBuf::new();
        if select::render_selection(&selection, options, raw, &mut buffer).is_err()
            || buffer.frame().is_err()
        {
            return failure(stderr, &output_limit_message());
        }
        // Per line, the same policy as whole mode: a failed write stops the
        // stream, and a closed pipe completes it.
        match write_stdout(stdout, buffer.as_bytes()) {
            OutputEnd::Written => {}
            OutputEnd::Closed => return EXIT_SUCCESS,
            OutputEnd::Failed(error) => return write_failure(stderr, &error),
        }
    }
}

/// Read a query file, refusing anything over the query ceiling.
fn read_query_file(path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|error| file_read_message(path, &error))?;
    let mut bytes = Vec::new();
    read_bounded(&mut file, MAX_QUERY_BYTES, &mut bytes).map_err(|error| match error {
        ReadError::Io(error) => file_read_message(path, &error),
        ReadError::Limit => query::too_long_message(),
    })?;
    String::from_utf8(bytes)
        .map_err(|_| format!("Error: query file {} is not valid UTF-8", path.display()))
}

/// The input of one whole-mode run.
enum LoadError {
    File(PathBuf, std::io::Error),
    Stdin,
    Limit,
}

impl LoadError {
    fn message(&self) -> String {
        match self {
            LoadError::File(path, error) => file_read_message(path, error),
            LoadError::Stdin => "Failed to read from standard input".to_string(),
            LoadError::Limit => input_limit_message(),
        }
    }
}

/// Load the data of one whole-mode run, bounded before it grows.
fn load_data(data: &DataRequest, stdin: &mut dyn Read) -> Result<Vec<u8>, LoadError> {
    let mut buffer = Vec::new();
    match data {
        DataRequest::File(path) => {
            let mut file =
                std::fs::File::open(path).map_err(|error| LoadError::File(path.clone(), error))?;
            read_bounded(&mut file, MAX_INPUT_BYTES, &mut buffer).map_err(|error| match error {
                ReadError::Io(error) => LoadError::File(path.clone(), error),
                ReadError::Limit => LoadError::Limit,
            })?;
            Ok(buffer)
        }
        DataRequest::Stdin => {
            read_bounded(stdin, MAX_INPUT_BYTES, &mut buffer)
                .map_err(|error| match error {
                    ReadError::Io(_) => LoadError::Stdin,
                    ReadError::Limit => LoadError::Limit,
                })?;
            Ok(buffer)
        }
    }
}

/// Why a bounded read stopped.
#[derive(Debug)]
enum ReadError {
    Io(std::io::Error),
    Limit,
}

/// Read until end of input, refusing to grow past `cap`.
fn read_bounded(
    reader: &mut dyn Read,
    cap: usize,
    buffer: &mut Vec<u8>,
) -> Result<(), ReadError> {
    let mut scratch = [0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut scratch).map_err(ReadError::Io)?;
        if read == 0 {
            return Ok(());
        }
        match buffer.len().checked_add(read) {
            Some(next) if next <= cap => buffer.extend_from_slice(&scratch[..read]),
            _ => return Err(ReadError::Limit),
        }
    }
}

/// Why a streamed line could not be read.
#[derive(Debug)]
enum LineError {
    Io,
    Limit,
}

/// Largest chunk one streamed read asks for.
const READ_CHUNK: usize = 64 * 1024;

/// A physical-line reader over a bounded, reused chunk buffer.
///
/// A line's payload is capped by `cap`; its framing is not. A physical line is
/// its payload followed by LF, by CRLF or by nothing at all at the end of input,
/// so a delimiter stays outside the cap: a payload of exactly `cap` bytes is a
/// line whichever of those endings it has, and one byte more is not. Framing is
/// exactly LF or CRLF, so a CR leaves the payload only when an LF follows it and
/// the two are consumed together as the delimiter. A CR anywhere else is payload,
/// and so is a CR at the end of input, because the end of input supplies no
/// delimiter and discards no payload byte.
///
/// Bytes move from the read chunk into the line as they are scanned, so each
/// accumulated byte is inspected once for that framing however long the line is,
/// and a known excess of the payload is refused before more input is asked for.
/// A CR is held on its own until the byte that decides it arrives, so the payload
/// buffer never grows past `cap`.
struct LineSource<'r> {
    reader: &'r mut dyn Read,
    /// Bytes read from the reader and not yet moved into a line.
    chunk: Vec<u8>,
    /// Offset of the next byte of `chunk` to inspect.
    at: usize,
    /// Whether the last byte inspected was a CR still awaiting the byte that
    /// decides it: an LF makes the pair a delimiter, anything else payload.
    pending_cr: bool,
    cap: usize,
}

impl<'r> LineSource<'r> {
    fn new(reader: &'r mut dyn Read, cap: usize) -> Self {
        Self {
            reader,
            chunk: Vec::new(),
            at: 0,
            pending_cr: false,
            cap,
        }
    }

    /// Read the next physical line's payload into `line`, or report end of input.
    fn next_line(&mut self, line: &mut Vec<u8>) -> Result<bool, LineError> {
        line.clear();
        self.pending_cr = false;
        let mut started = false;
        loop {
            while self.at < self.chunk.len() {
                let byte = self.chunk[self.at];
                self.at += 1;
                started = true;
                if self.pending_cr {
                    self.pending_cr = false;
                    if byte == b'\n' {
                        // A CRLF delimiter: the held CR was framing, not payload.
                        return Ok(true);
                    }
                    // Anything else keeps the CR as payload, and this byte still
                    // has to be placed on its own.
                    self.push(line, b'\r')?;
                }
                match byte {
                    b'\n' => return Ok(true),
                    // Only the byte after it says whether this CR is framing.
                    b'\r' => self.pending_cr = true,
                    _ => self.push(line, byte)?,
                }
            }
            if !self.refill()? {
                if self.pending_cr {
                    // The end of input is no delimiter, so a held CR is payload
                    // rather than half of a CRLF pair.
                    self.pending_cr = false;
                    self.push(line, b'\r')?;
                }
                // A final line without a delimiter is still a line.
                return if started { Ok(true) } else { Ok(false) };
            }
        }
    }

    /// Append one payload byte, refusing a known excess before the buffer grows.
    fn push(&self, line: &mut Vec<u8>, byte: u8) -> Result<(), LineError> {
        if line.len() >= self.cap {
            return Err(LineError::Limit);
        }
        line.push(byte);
        Ok(())
    }

    /// Replace the fully consumed chunk with one bounded read; `Ok(false)` at the
    /// end of input.
    fn refill(&mut self) -> Result<bool, LineError> {
        self.chunk.clear();
        self.at = 0;
        self.chunk.resize(READ_CHUNK, 0);
        let read = self
            .reader
            .read(&mut self.chunk)
            .map_err(|_| LineError::Io)?;
        self.chunk.truncate(read);
        Ok(read > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn parse(items: &[&str]) -> Result<Parsed, UsageError> {
        parse_arguments(&arguments(items))
    }

    fn run_with(items: &[&str], input: &[u8]) -> (u8, String, String) {
        let mut stdin = std::io::Cursor::new(input.to_vec());
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run(
            items.iter().map(OsString::from),
            &mut stdin,
            &mut stdout,
            &mut stderr,
        );
        (
            code,
            String::from_utf8(stdout).expect("stdout should be UTF-8"),
            String::from_utf8(stderr).expect("stderr should be UTF-8"),
        )
    }

    /// A temp directory that removes itself, with its contents, when dropped.
    struct ScratchDir {
        path: std::path::PathBuf,
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    /// A temp file that removes itself when the test ends.
    struct Scratch {
        _dir: ScratchDir,
        path: std::path::PathBuf,
    }

    impl Scratch {
        fn new(name: &str, contents: &[u8]) -> Self {
            use std::io::Write as _;
            use std::sync::atomic::{AtomicU64, Ordering};

            static COUNTER: AtomicU64 = AtomicU64::new(0);

            let base = std::env::temp_dir();
            let mut attempt = 0;
            let created = loop {
                let candidate = base.join(format!(
                    "jql-cli-{}-{}-{name}",
                    std::process::id(),
                    COUNTER.fetch_add(1, Ordering::Relaxed)
                ));
                let mut builder = std::fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt as _;
                    builder.mode(0o700);
                }
                match builder.create(&candidate) {
                    Ok(()) => break candidate,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 64 =>
                    {
                        attempt += 1;
                    }
                    Err(error) => panic!("scratch directory should be creatable: {error}"),
                }
            };

            let dir = ScratchDir { path: created };
            let path = dir.path.join(name);
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .expect("scratch file should be writable");
            file.write_all(contents)
                .expect("scratch file should be writable");
            drop(file);

            Self { _dir: dir, path }
        }

        fn text(&self) -> String {
            self.path.display().to_string()
        }
    }

    #[test]
    fn identity_and_wording_are_pinned() {
        assert_eq!(VERSION, "jql 9.0.6");
        assert_eq!(EXIT_SUCCESS, 0);
        assert_eq!(EXIT_RUNTIME, 1);
        assert_eq!(EXIT_USAGE, 2);
        assert_eq!(GENERIC_USAGE, "jql [OPTIONS] [QUERY] [OPTIONAL_FILE]");
        assert_eq!(DESERIALIZE_FAILED, "Failed to deserialize the JSON data");
        assert_eq!(VALID, "Valid JSON file or content");
        assert_eq!(INVALID, "Invalid JSON file or content");
        assert_eq!(WRITE_FAILED, "Failed to write standard output");
        assert_eq!(MAX_INPUT_BYTES, 16 * 1024 * 1024);
        assert_eq!(MAX_OUTPUT_BYTES, 32 * 1024 * 1024);
        // The cap diagnostics keep their magnitudes and their single trailing LF.
        assert_eq!(input_limit_message(), "Input is longer than 16777216 bytes");
        assert_eq!(
            output_limit_message(),
            "Output is longer than 33554432 bytes"
        );
        assert_eq!(
            crate::query::too_long_message(),
            "Query is longer than 16384 bytes"
        );
        assert_eq!(
            crate::query::too_many_units_message(),
            "Query has more than 1024 steps and indices"
        );
        assert_eq!(
            crate::select::SelectionError::IdsExhausted {
                limit: crate::select::MAX_CREATED_IDS
            }
            .message(),
            "Query selects more than 1048576 values"
        );
    }

    #[test]
    fn parses_flags_positionals_and_bundles() {
        assert_eq!(
            parse(&["-i", "\"a\""]).unwrap(),
            Parsed::Run(Request {
                flags: {
                    let mut flags = Flags::default();
                    flags.insert(Flag::Inline);
                    flags
                },
                query: Some(QueryRequest::Inline("\"a\"".to_string())),
                data: DataRequest::Stdin,
            })
        );

        // A lone positional is the query; a second one is a data file.
        match parse(&["\"a\"", "data.json"]).unwrap() {
            Parsed::Run(request) => {
                assert_eq!(request.data, DataRequest::File(PathBuf::from("data.json")));
            }
            other => panic!("unexpected {other:?}"),
        }

        // Bundles set each switch they name.
        match parse(&["-sS", "\"a\""]).unwrap() {
            Parsed::Run(request) => {
                assert!(request.flags.contains(Flag::Stream));
                assert!(request.flags.contains(Flag::SortKeys));
                assert!(!request.flags.contains(Flag::Inline));
            }
            other => panic!("unexpected {other:?}"),
        }

        // `--` ends option parsing, and a lone `-` is a data file name.
        match parse(&["--", "-i", "file"]).unwrap() {
            Parsed::Run(request) => {
                assert!(!request.flags.contains(Flag::Inline));
                assert_eq!(request.query, Some(QueryRequest::Inline("-i".to_string())));
                assert_eq!(request.data, DataRequest::File(PathBuf::from("file")));
            }
            other => panic!("unexpected {other:?}"),
        }
        match parse(&["\"a\"", "-"]).unwrap() {
            Parsed::Run(request) => {
                assert_eq!(request.data, DataRequest::File(PathBuf::from("-")));
            }
            other => panic!("unexpected {other:?}"),
        }

        // No flag turns a positional into JSON text: a second positional is
        // always a data file, `--inline` included.
        match parse(&["-i", "\"a\"", "{\"a\":1}"]).unwrap() {
            Parsed::Run(request) => {
                assert!(request.flags.contains(Flag::Inline));
                assert_eq!(request.data, DataRequest::File(PathBuf::from("{\"a\":1}")));
            }
            other => panic!("unexpected {other:?}"),
        }

        // With `--query` or `--validate` the lone positional is the data file.
        match parse(&["-q", "q.txt", "data.json"]).unwrap() {
            Parsed::Run(request) => {
                assert_eq!(request.query, Some(QueryRequest::File(PathBuf::from("q.txt"))));
                assert_eq!(request.data, DataRequest::File(PathBuf::from("data.json")));
            }
            other => panic!("unexpected {other:?}"),
        }
        match parse(&["-v", "data.json"]).unwrap() {
            Parsed::Run(request) => {
                assert_eq!(request.query, None);
                assert_eq!(request.data, DataRequest::File(PathBuf::from("data.json")));
            }
            other => panic!("unexpected {other:?}"),
        }
        match parse(&["-v", "-r", "-s"]).unwrap() {
            Parsed::Run(request) => {
                assert!(request.flags.contains(Flag::RawString));
                assert!(request.flags.contains(Flag::Stream));
                assert_eq!(request.data, DataRequest::Stdin);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn query_option_takes_separate_and_attached_values() {
        for items in [
            arguments(&["--query", "q.txt", "\"a\""]),
            arguments(&["--query=q.txt", "\"a\""]),
            arguments(&["-q", "q.txt", "\"a\""]),
            arguments(&["-qq.txt", "\"a\""]),
            arguments(&["-sq", "q.txt", "\"a\""]),
            arguments(&["-sq=q.txt", "\"a\""]),
        ] {
            match parse_arguments(&items) {
                Ok(Parsed::Run(request)) => {
                    assert_eq!(
                        request.query,
                        Some(QueryRequest::File(PathBuf::from("q.txt"))),
                        "{items:?}"
                    );
                }
                other => panic!("{items:?} gave {other:?}"),
            }
        }
    }

    #[test]
    fn reports_usage_failures_in_the_conventional_form() {
        let tip_for = |argument: &str| format!("to pass '{argument}' as a value, use '-- {argument}'");
        let cases: [(&[&str], &str, Option<&str>, Option<String>); 9] = [
            (
                &["--nope"],
                "error: unexpected argument '--nope' found",
                Some("Usage: jql [OPTIONS] [QUERY] [OPTIONAL_FILE]"),
                Some(tip_for("--nope")),
            ),
            (
                &["-z"],
                "error: unexpected argument '-z' found",
                Some("Usage: jql [OPTIONS] [QUERY] [OPTIONAL_FILE]"),
                Some(tip_for("-z")),
            ),
            (
                &["\"a\"", "b", "c"],
                "error: unexpected argument 'c' found",
                Some("Usage: jql [OPTIONS] [QUERY] [OPTIONAL_FILE]"),
                None,
            ),
            (
                &["-i", "-i", "\"a\""],
                "error: the argument '--inline' cannot be used multiple times",
                Some("Usage: jql [OPTIONS] [QUERY] [OPTIONAL_FILE]"),
                None,
            ),
            (
                &["--query", "a", "--query", "b"],
                "error: the argument '--query <FILE>' cannot be used multiple times",
                Some("Usage: jql [OPTIONS] [QUERY] [OPTIONAL_FILE]"),
                None,
            ),
            (
                &["--inline=maybe", "\"moon\""],
                "error: unexpected value 'maybe' for '--inline' found; no more were expected",
                Some("Usage: jql --inline [QUERY] [OPTIONAL_FILE]"),
                None,
            ),
            (
                &["--sort-keys=maybe", "\"moon\""],
                "error: unexpected value 'maybe' for '--sort-keys' found; no more were expected",
                Some("Usage: jql --sort-keys [QUERY] [OPTIONAL_FILE]"),
                None,
            ),
            (
                &["--query"],
                "error: a value is required for '--query <FILE>' but none was supplied",
                None,
                None,
            ),
            (
                &["-q"],
                "error: a value is required for '--query <FILE>' but none was supplied",
                None,
                None,
            ),
        ];
        for (items, message, usage, tip) in cases {
            let error = parse(items).expect_err("usage should fail");
            assert_eq!(format!("error: {}", error.message), message, "{items:?}");
            // The stored usage line omits the `Usage: ` the diagnostic adds.
            assert_eq!(
                error.usage.as_deref(),
                usage.map(|usage| usage.trim_start_matches("Usage: ")),
                "{items:?}"
            );
            assert_eq!(error.tip, tip, "{items:?}");
            let rendered = error.render();
            assert!(rendered.starts_with(&format!("{message}\n\n")), "{items:?}");
            assert!(rendered.ends_with("For more information, try '--help'.\n"));
            match &error.tip {
                Some(tip) => assert!(
                    rendered.contains(&format!("  tip: {tip}\n\n")),
                    "{items:?} produced {rendered:?}"
                ),
                None => assert!(!rendered.contains("tip:"), "{items:?}"),
            }
            match usage {
                Some(usage) => assert!(rendered.contains(&format!("{usage}\n\n"))),
                None => assert!(!rendered.contains("Usage:")),
            }
        }
    }

    #[test]
    fn conflicts_name_the_first_option_and_keep_the_rest_in_usage() {
        let cases: [(&[&str], &str, &str); 9] = [
            (
                &["-v", "-i"],
                "error: the argument '--validate' cannot be used with '--inline'",
                "Usage: jql --validate [QUERY] [OPTIONAL_FILE]",
            ),
            (
                &["-v", "-i", "\"a\""],
                "error: the argument '--validate' cannot be used with '--inline'",
                "Usage: jql --validate <QUERY> [OPTIONAL_FILE]",
            ),
            (
                &["-i", "-v", "\"a\""],
                "error: the argument '--inline' cannot be used with '--validate'",
                "Usage: jql --inline <QUERY> [OPTIONAL_FILE]",
            ),
            (
                &["-v", "-S", "-r", "-s"],
                "error: the argument '--validate' cannot be used with '--sort-keys'",
                "Usage: jql --validate --raw-string --stream [QUERY] [OPTIONAL_FILE]",
            ),
            (
                &["-i", "-v", "-s", "sample.json"],
                "error: the argument '--inline' cannot be used with '--validate'",
                "Usage: jql --inline --stream <QUERY> [OPTIONAL_FILE]",
            ),
            (
                &["-v", "-q", "q.txt"],
                "error: the argument '--validate' cannot be used with '--query <FILE>'",
                "Usage: jql --validate [QUERY] [OPTIONAL_FILE]",
            ),
            (
                &["-q", "q.txt", "-v"],
                "error: the argument '--query <FILE>' cannot be used with '--validate'",
                "Usage: jql --query <FILE> [QUERY] [OPTIONAL_FILE]",
            ),
            (
                &["-S", "-v", "-i"],
                "error: the argument '--sort-keys' cannot be used with '--validate'",
                "Usage: jql --sort-keys --inline [QUERY] [OPTIONAL_FILE]",
            ),
            (
                // The supervisor's own conflict probe.
                &["--inline", "--validate", "--stream"],
                "error: the argument '--inline' cannot be used with '--validate'",
                "Usage: jql --inline --stream [QUERY] [OPTIONAL_FILE]",
            ),
        ];
        for (items, message, usage) in cases {
            let error = parse(items).expect_err("usage should fail");
            assert_eq!(format!("error: {}", error.message), message, "{items:?}");
            assert_eq!(
                error.usage.as_deref(),
                Some(usage.trim_start_matches("Usage: ")),
                "{items:?}"
            );
            // A conflict error carries no end-of-options tip.
            assert_eq!(error.tip, None, "{items:?}");
        }
    }

    #[test]
    fn two_files_with_query_or_validate_are_rejected() {
        for (items, first, second) in [
            (arguments(&["-q", "q.txt", "a", "b"]), "a", "b"),
            (arguments(&["-v", "a", "b"]), "a", "b"),
            (
                arguments(&["--validate", "first.json", "second.json"]),
                "first.json",
                "second.json",
            ),
            (
                arguments(&["--query", "query.txt", "first.json", "second.json"]),
                "first.json",
                "second.json",
            ),
        ] {
            let error = parse_arguments(&items).expect_err("usage should fail");
            assert_eq!(
                error.message,
                format!(
                    "'{first}' and '{second}' were both provided, but only one file is read with --validate or --query"
                ),
                "{items:?}"
            );
            // Two data files print the generic usage line, never a flags line.
            assert_eq!(error.usage.as_deref(), Some(GENERIC_USAGE), "{items:?}");
            assert_eq!(error.tip, None, "{items:?}");
        }
    }

    #[test]
    fn missing_query_uses_the_pinned_usage() {
        let error = parse(&[]).expect_err("usage should fail");
        assert_eq!(
            error.message,
            "the following required arguments were not provided:\n  <QUERY>"
        );
        assert_eq!(error.usage.as_deref(), Some("jql <QUERY> [OPTIONAL_FILE]"));
        assert_eq!(
            error.render(),
            "error: the following required arguments were not provided:\n  <QUERY>\n\nUsage: jql <QUERY> [OPTIONAL_FILE]\n\nFor more information, try '--help'.\n"
        );

        // Active flags stay in the usage line.
        let error = parse(&["-s"]).expect_err("usage should fail");
        assert_eq!(
            error.usage.as_deref(),
            Some("jql --stream <QUERY> [OPTIONAL_FILE]")
        );
    }

    #[test]
    fn help_and_version_win_where_they_appear() {
        assert_eq!(parse(&["--help"]).unwrap(), Parsed::LongHelp);
        assert_eq!(parse(&["-h"]).unwrap(), Parsed::Help);
        assert_eq!(parse(&["-sh", "\"a\""]).unwrap(), Parsed::Help);
        assert_eq!(parse(&["--version"]).unwrap(), Parsed::Version);
        assert_eq!(parse(&["-V"]).unwrap(), Parsed::Version);

        let (code, stdout, stderr) = run_with(&["--version"], b"");
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "jql 9.0.6\n");
        assert!(stderr.is_empty());

        // Both spellings print the original tool's compact usage sheet: the
        // recorded process output, byte for byte, with one final LF.
        let recorded = concat!(
            "jql - JSON Query Language - is a fast and simple command-line tool to manipulate JSON data.\n",
            "\n",
            "Usage: jql [OPTIONS] [QUERY] [OPTIONAL_FILE]\n",
            "\n",
            "Arguments:\n",
            "  [QUERY]          Query to apply to the JSON data\n",
            "  [OPTIONAL_FILE]  JSON file to use\n",
            "\n",
            "Options:\n",
            "  -i, --inline        Inline the JSON output\n",
            "  -q, --query <FILE>  Read the query from file\n",
            "  -r, --raw-string    Write to stdout without JSON double-quotes (string only)\n",
            "  -S, --sort-keys     Sort the keys of every object in the JSON output\n",
            "  -s, --stream        Read a stream of JSON data line by line\n",
            "  -v, --validate      Validate the JSON data\n",
            "  -h, --help          Print help (see more with '--help')\n",
            "  -V, --version       Print version\n",
        );
        assert_eq!(HELP, recorded);
        for spelling in [["-h"], ["--help"]] {
            let (code, stdout, stderr) = run_with(&spelling, b"");
            assert_eq!(code, EXIT_SUCCESS, "{spelling:?}");
            assert!(stderr.is_empty(), "{spelling:?}");
            assert_eq!(stdout, recorded, "{spelling:?}");
            assert!(
                stdout.ends_with("  -V, --version       Print version\n"),
                "{spelling:?}"
            );
            // One sheet, one final LF, and no blank line after it.
            assert_eq!(stdout.matches('\n').count(), 17, "{spelling:?}");
            assert!(!stdout.ends_with("\n\n"), "{spelling:?}");
            // The extended query tutorial belongs to upstream, not the original.
            assert!(
                !stdout.contains("A query is sequence of tokens"),
                "{spelling:?}"
            );
            assert!(!stdout.contains("see a summary with '-h'"), "{spelling:?}");
        }
    }

    #[test]
    fn smoke_range_and_stream() {
        // stdin {"a":[10,20,30]} with -i '"a"[2:0]'
        let (code, stdout, stderr) = run_with(&["-i", "\"a\"[2:0]"], br#"{"a":[10,20,30]}"#);
        assert_eq!(code, EXIT_SUCCESS);
        assert!(stderr.is_empty());
        assert_eq!(stdout, "[30,20,10]\n");

        // Two lines {"a":1} and {"a":2} with -si '"a"'
        let (code, stdout, stderr) = run_with(&["-si", "\"a\""], b"{\"a\":1}\n{\"a\":2}\n");
        assert_eq!(code, EXIT_SUCCESS);
        assert!(stderr.is_empty());
        assert_eq!(stdout, "1\n2\n");
    }

    #[test]
    fn the_second_positional_is_always_a_data_file() {
        // `--inline` compacts the result; it never reads JSON off the argument,
        // so the second positional is opened as a file and fails to open here.
        let (code, stdout, stderr) = run_with(&["-i", "\"a\"", "{\"a\":7}"], b"{\"a\":7}");
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stdout.is_empty());
        assert!(
            stderr.starts_with("Error: Failed to read from file {\"a\":7}\n\nCaused by:\n    "),
            "{stderr}"
        );

        // A real file named by the second positional supplies the data.
        let data = Scratch::new("second-positional.json", br#"{"a":7}"#);
        let (code, stdout, stderr) = run_with(&["-i", "\"a\"", &data.text()], b"ignored");
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "7\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn raw_strings_strip_the_whole_terminal_lf_run() {
        let (code, stdout, _) = run_with(&["-r", "\"a\""], br#"{"a":"hi\n"}"#);
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "hi\n");

        // Interior LFs stay and the whole terminal run goes, so the framing LF is
        // the only one the transport adds.
        let (code, stdout, stderr) = run_with(&["-r", "\"a\""], br#"{"a":"hi\n\nthere\n\n\n"}"#);
        assert_eq!(code, EXIT_SUCCESS);
        assert!(stderr.is_empty());
        assert_eq!(stdout, "hi\n\nthere\n");

        // A value of nothing but LFs still writes its own framing LF.
        let (code, stdout, _) = run_with(&["-r", "\"a\""], br#"{"a":"\n\n\n"}"#);
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "\n");

        // Every result of a sequence is framed locally, whatever its neighbours
        // hold, so the three results stay three lines.
        let (code, stdout, stderr) = run_with(
            &["-r", "\"a\""],
            br#"{"a":"one\ntwo\n\n"}{"a":"\n\n"}{"a":"three"}"#,
        );
        assert_eq!(code, EXIT_SUCCESS);
        assert!(stderr.is_empty());
        assert_eq!(stdout, "one\ntwo\n\nthree\n");

        // Stream mode applies the same rule one line at a time.
        let (code, stdout, _) = run_with(&["-sr", "\"a\""], b"{\"a\":\"x\\n\\n\"}\n{\"a\":\"y\"}\n");
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "x\ny\n");

        // Without the raw form the value keeps its quotes and escapes.
        let (code, stdout, _) = run_with(&["\"a\""], br#"{"a":"hi\n"}"#);
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "\"hi\\n\"\n");

        // `--inline` keeps precedence: the compact structural form, untrimmed.
        let (code, stdout, _) = run_with(&["-ri", "\"a\""], br#"{"a":"hi\n\n"}"#);
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "\"hi\\n\\n\"\n");
    }

    #[test]
    fn sort_keys_reaches_every_level() {
        let (code, stdout, _) = run_with(
            &["-S", "\"a\""],
            br#"{"a":{"z":1,"b":{"y":2,"c":3}}}"#,
        );
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(
            stdout,
            "{\n  \"b\": {\n    \"c\": 3,\n    \"y\": 2\n  },\n  \"z\": 1\n}\n"
        );

        // The compact form sorts the same way, on one line.
        let (code, stdout, _) = run_with(
            &["-Si", "\"a\""],
            br#"{"a":{"z":1,"b":{"y":2,"c":3}}}"#,
        );
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "{\"b\":{\"c\":3,\"y\":2},\"z\":1}\n");
    }

    #[test]
    fn validate_reports_each_unit_on_its_own_channel() {
        // A valid unit reports on standard output and writes no error.
        let (code, stdout, stderr) = run_with(&["-v"], br#"{"a":1}"#);
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "Valid JSON file or content\n");
        assert!(stderr.is_empty());

        // An invalid unit reports on standard error and writes no output. Two
        // values are not one admitted value, and empty input is not one either.
        for input in [&b"{"[..], b"{}{}", b"", b" \n\t", b"1.0", b"-0"] {
            let (code, stdout, stderr) = run_with(&["-v"], input);
            assert_eq!(code, EXIT_RUNTIME, "{input:?}");
            assert!(stdout.is_empty(), "{input:?} wrote {stdout:?}");
            assert_eq!(stderr, "Invalid JSON file or content\n", "{input:?}");
        }

        // Streamed validation keeps the verdicts of the lines that passed, and
        // its failure goes to standard error.
        let (code, stdout, stderr) = run_with(&["-vs"], b"1\n2\n}\n");
        assert_eq!(code, EXIT_RUNTIME);
        assert_eq!(
            stdout,
            "Valid JSON file or content\nValid JSON file or content\n"
        );
        assert_eq!(stderr, "Invalid JSON file or content\n");

        let (code, stdout, stderr) = run_with(&["-vs"], b"1\n2\n");
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(
            stdout,
            "Valid JSON file or content\nValid JSON file or content\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn stream_input_handles_crlf_and_a_missing_final_lf() {
        let (code, stdout, _) = run_with(&["-si", "\"a\""], b"{\"a\":1}\r\n{\"a\":2}");
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "1\n2\n");
    }

    #[test]
    fn stream_accepts_empty_input_and_rejects_blank_lines() {
        let (code, stdout, stderr) = run_with(&["-si", "\"a\""], b"");
        assert_eq!(code, EXIT_SUCCESS);
        assert!(stdout.is_empty());
        assert!(stderr.is_empty());

        let (code, stdout, stderr) = run_with(&["-si", "\"a\""], b"{\"a\":1}\n\n{\"a\":2}\n");
        assert_eq!(code, EXIT_RUNTIME);
        assert_eq!(stdout, "1\n");
        assert_eq!(stderr, "Failed to deserialize the JSON data\n");
    }

    #[test]
    fn stream_keeps_prior_output_and_stops_at_the_first_failure() {
        let (code, stdout, stderr) = run_with(&["-si", "\"a\""], b"{\"a\":1}\n{\"a\":2}\nnope\n{\"a\":4}\n");
        assert_eq!(code, EXIT_RUNTIME);
        assert_eq!(stdout, "1\n2\n");
        assert_eq!(stderr, "Failed to deserialize the JSON data\n");

        let (code, stdout, stderr) = run_with(&["-si", "\"b\""], b"{\"b\":1}\n{\"a\":2}\n");
        assert_eq!(code, EXIT_RUNTIME);
        assert_eq!(stdout, "1\n");
        assert_eq!(stderr, "Key \"b\" doesn't exist in parent {\"a\":2}\n");
    }

    #[test]
    fn stream_defers_an_unusable_query_until_input_exists() {
        let (code, stdout, stderr) = run_with(&["-si", "bogus"], b"");
        assert_eq!(code, EXIT_SUCCESS);
        assert!(stdout.is_empty());
        assert!(stderr.is_empty());

        let (code, stdout, stderr) = run_with(&["-si", "bogus"], b"{}\n");
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stdout.is_empty());
        assert_eq!(stderr, "Unable to parse input bogus\n");

        // The query is reported before the line's own data is examined.
        let (code, _, stderr) = run_with(&["-si", "bogus"], b"not json\n");
        assert_eq!(code, EXIT_RUNTIME);
        assert_eq!(stderr, "Unable to parse input bogus\n");
    }

    #[test]
    fn whole_mode_writes_nothing_when_a_later_document_fails() {
        let (code, stdout, stderr) = run_with(&["-i", "\"a\""], br#"{"a":1} {"a":2} {oops"#);
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stdout.is_empty());
        assert_eq!(stderr, "Failed to deserialize the JSON data\n");

        // A selection failure is reported, and also writes nothing.
        let (code, stdout, stderr) = run_with(&["-i", "\"b\""], br#"{"a":1}"#);
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stdout.is_empty());
        assert_eq!(stderr, "Key \"b\" doesn't exist in parent {\"a\":1}\n");

        // A clean sequence renders one framed result per document.
        let (code, stdout, _) = run_with(&["-i", "\"a\""], br#"{"a":1}{"a":2}"#);
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "1\n2\n");
    }

    #[test]
    fn whole_mode_requires_at_least_one_value() {
        // A whole-mode unit has to hold a value: empty input and whitespace
        // alone are a failed deserialize, not an empty success.
        for input in [&b""[..], b" \n\t", b"\r\n \t "] {
            let (code, stdout, stderr) = run_with(&["-i", "\"a\""], input);
            assert_eq!(code, EXIT_RUNTIME, "{input:?}");
            assert!(stdout.is_empty(), "{input:?}");
            assert_eq!(stderr, "Failed to deserialize the JSON data\n", "{input:?}");
        }

        // Empty streaming input still succeeds, one line at a time.
        let (code, stdout, stderr) = run_with(&["-si", "\"a\""], b"");
        assert_eq!(code, EXIT_SUCCESS);
        assert!(stdout.is_empty());
        assert!(stderr.is_empty());
    }

    #[test]
    fn whole_mode_lets_a_late_malformed_document_win() {
        let (code, stdout, stderr) = run_with(&["-i", "\"b\""], br#"{"a":1} {"a":2} {"a":"#);
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stdout.is_empty());
        assert_eq!(stderr, "Failed to deserialize the JSON data\n");
    }

    #[test]
    fn whole_mode_reports_query_failures_before_reading_data() {
        let (code, stdout, stderr) = run_with(&["-i", "bogus"], b"{not json");
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stdout.is_empty());
        assert_eq!(stderr, "Unable to parse input bogus\n");

        let (code, _, stderr) = run_with(&["-i", ""], b"{}");
        assert_eq!(code, EXIT_RUNTIME);
        assert_eq!(stderr, "Query is empty\n");

        let (code, _, stderr) = run_with(&["-i", "[18446744073709551616]"], b"[]");
        assert_eq!(code, EXIT_RUNTIME);
        assert_eq!(stderr, "Unable to parse input [18446744073709551616]\n");
    }

    #[test]
    fn an_empty_query_is_empty_and_a_blank_one_is_a_syntax_error() {
        // No bytes at all is the empty query.
        let (code, stdout, stderr) = run_with(&["-i", ""], b"{}");
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stdout.is_empty());
        assert_eq!(stderr, "Query is empty\n");

        // Admitted whitespace alone is a syntax failure that keeps every byte and
        // gains the framing LF.
        for blank in [" ", "\t", "  \n ", " \t\n\u{0b}\u{0c}\r"] {
            let (code, stdout, stderr) = run_with(&["-i", blank], b"{}");
            assert_eq!(code, EXIT_RUNTIME, "{blank:?}");
            assert!(stdout.is_empty(), "{blank:?}");
            assert_eq!(
                stderr,
                format!("Unable to parse input {blank}\n"),
                "{blank:?}"
            );
        }

        // A query file is read the same way.
        let blank_file = Scratch::new("blank-query.txt", b" \n");
        let (code, _, stderr) = run_with(&["-q", &blank_file.text()], b"{}");
        assert_eq!(code, EXIT_RUNTIME);
        assert_eq!(stderr, "Unable to parse input  \n\n");

        // A stream still defers the failure until a line exists.
        let (code, stdout, stderr) = run_with(&["-si", " "], b"");
        assert_eq!(code, EXIT_SUCCESS);
        assert!(stdout.is_empty());
        assert!(stderr.is_empty());
        let (code, _, stderr) = run_with(&["-si", " "], b"{}\n");
        assert_eq!(code, EXIT_RUNTIME);
        assert_eq!(stderr, "Unable to parse input  \n");
    }

    #[test]
    fn a_file_uses_whole_mode_even_with_stream() {
        let data = Scratch::new("stream-ignored.json", br#"{"a":1}{"a":2}"#);
        let (code, stdout, stderr) = run_with(&["-s", "\"a\"", &data.text()], b"ignored");
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "1\n2\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn a_query_file_supplies_the_query() {
        let query_file = Scratch::new("query.txt", b" \"a\" \n");
        let data = Scratch::new("query-data.json", br#"{"a":5}"#);
        let (code, stdout, _) = run_with(&["-q", &query_file.text(), &data.text()], b"");
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "5\n");

        let (code, _, stderr) = run_with(&["-q", "/nonexistent/query.txt"], b"");
        assert_eq!(code, EXIT_RUNTIME);
        assert!(
            stderr.starts_with("Error: Failed to read from file /nonexistent/query.txt\n\nCaused by:\n    "),
            "{stderr}"
        );
    }

    #[test]
    fn unreadable_data_files_use_the_error_wording() {
        let (code, _, stderr) = run_with(&["\"a\"", "-"], b"");
        assert_eq!(code, EXIT_RUNTIME);
        assert!(
            stderr.starts_with("Error: Failed to read from file -\n\nCaused by:\n    "),
            "{stderr}"
        );
    }

    #[test]
    fn reads_are_bounded_before_growth() {
        let mut input: &[u8] = b"abcdef";
        let mut buffer = Vec::new();
        read_bounded(&mut input, 8, &mut buffer).expect("six bytes fit eight");
        assert_eq!(buffer, b"abcdef");

        let mut input: &[u8] = b"abcdef";
        let mut buffer = Vec::new();
        assert!(matches!(
            read_bounded(&mut input, 4, &mut buffer),
            Err(ReadError::Limit)
        ));
        assert!(buffer.is_empty(), "nothing is appended past the cap");

        // Standard input past the ceiling is refused before any parse.
        let huge = vec![b' '; MAX_INPUT_BYTES + 1];
        let (code, stdout, stderr) = run_with(&["\"a\""], &huge);
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stdout.is_empty());
        assert_eq!(stderr, "Input is longer than 16777216 bytes\n");

        // The ceiling itself is inclusive: exactly 16 MiB is read, and then
        // fails as a document rather than as an over-long input.
        let at_cap = vec![b' '; MAX_INPUT_BYTES];
        let (code, stdout, stderr) = run_with(&["\"a\""], &at_cap);
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stdout.is_empty());
        assert_eq!(stderr, "Failed to deserialize the JSON data\n");
    }

    #[test]
    fn a_streamed_line_capped_exactly_is_read_and_one_byte_more_is_not() {
        // The payload ceiling is inclusive and its framing is free: a 16 MiB
        // payload is one line whether it ends in LF, in CRLF or in nothing.
        let payload = format!("\"{}\"", "a".repeat(MAX_INPUT_BYTES - 2));
        assert_eq!(payload.len(), MAX_INPUT_BYTES);
        for ending in ["\n", "\r\n", ""] {
            let input = format!("{payload}{ending}");
            let (code, stdout, stderr) = run_with(&["-vs"], input.as_bytes());
            assert_eq!(code, EXIT_SUCCESS, "{ending:?}");
            assert_eq!(stdout, "Valid JSON file or content\n", "{ending:?}");
            assert!(stderr.is_empty(), "{ending:?}");
        }

        // A true one-byte excess is refused, and the lines before it stay.
        let over = format!("\"{}\"", "a".repeat(MAX_INPUT_BYTES - 1));
        assert_eq!(over.len(), MAX_INPUT_BYTES + 1);
        for ending in ["\n", "\r\n", ""] {
            let input = format!("1\n{over}{ending}");
            let (code, stdout, stderr) = run_with(&["-vs"], input.as_bytes());
            assert_eq!(code, EXIT_RUNTIME, "{ending:?}");
            assert_eq!(stdout, "Valid JSON file or content\n", "{ending:?}");
            assert_eq!(
                stderr, "Input is longer than 16777216 bytes\n",
                "{ending:?}"
            );
        }
    }

    #[test]
    fn line_sources_split_on_lf_only() {
        let mut input: &[u8] = b"a\r\nb\n\nc";
        let mut lines = LineSource::new(&mut input, 16);
        let mut line = Vec::new();
        assert!(lines.next_line(&mut line).unwrap());
        assert_eq!(line, b"a");
        assert!(lines.next_line(&mut line).unwrap());
        assert_eq!(line, b"b");
        assert!(lines.next_line(&mut line).unwrap());
        assert_eq!(line, b"");
        assert!(lines.next_line(&mut line).unwrap());
        assert_eq!(line, b"c");
        assert!(!lines.next_line(&mut line).unwrap());

        let mut input: &[u8] = b"";
        let mut lines = LineSource::new(&mut input, 16);
        assert!(!lines.next_line(&mut line).unwrap());

        // A line that cannot fit the cap is refused instead of growing.
        let mut input: &[u8] = b"abcdefghij";
        let mut lines = LineSource::new(&mut input, 4);
        assert!(matches!(lines.next_line(&mut line), Err(LineError::Limit)));
    }

    #[test]
    fn line_payload_cap_is_inclusive_and_its_framing_is_free() {
        // A payload of exactly the cap is a whole line with any of the three
        // endings: LF, CRLF, or nothing at all.
        for input in [&b"abcdefgh\n"[..], b"abcdefgh\r\n", b"abcdefgh"] {
            let mut source: &[u8] = input;
            let mut lines = LineSource::new(&mut source, 8);
            let mut line = Vec::new();
            assert!(
                lines.next_line(&mut line).expect("a capped payload fits"),
                "{input:?}"
            );
            assert_eq!(line, b"abcdefgh", "{input:?}");
            assert!(
                !lines.next_line(&mut line).expect("input ends"),
                "{input:?}"
            );
        }

        // One byte past the cap is refused with every ending.
        for input in [&b"abcdefghi\n"[..], b"abcdefghi\r\n", b"abcdefghi"] {
            let mut source: &[u8] = input;
            let mut lines = LineSource::new(&mut source, 8);
            let mut line = Vec::new();
            assert!(
                matches!(lines.next_line(&mut line), Err(LineError::Limit)),
                "{input:?}"
            );
        }

        // An over-long line is refused as soon as a payload byte past the cap is
        // known, so the stop never waits for the end of the line and the payload
        // buffer itself never grows past the cap.
        let long = vec![b'a'; 4 * 1024 * 1024];
        let mut source: &[u8] = &long;
        let mut lines = LineSource::new(&mut source, 8);
        let mut line = Vec::new();
        assert!(matches!(lines.next_line(&mut line), Err(LineError::Limit)));
        assert_eq!(line.len(), 8, "stopped after {} bytes", line.len());

        // Capped lines follow one another across every ending.
        let mut source: &[u8] = b"abcdefgh\r\nabcdefgh\nabcdefgh";
        let mut lines = LineSource::new(&mut source, 8);
        let mut line = Vec::new();
        for _ in 0..3 {
            assert!(lines.next_line(&mut line).expect("a capped payload fits"));
            assert_eq!(line, b"abcdefgh");
        }
        assert!(!lines.next_line(&mut line).expect("input ends"));
    }

    #[test]
    fn physical_framing_is_not_returned_as_payload() {
        // The delimiter is exactly LF or CRLF, so the only CR left out of a
        // payload is the one an LF follows. A CR anywhere else, the end of input
        // included, is payload: the end of input supplies no delimiter and
        // discards no payload byte.
        for (input, expected) in [
            (&b"a\n"[..], &b"a"[..]),
            (b"a\r\n", b"a"),
            (b"\r\n", b""),
            (b"a\rb\n", b"a\rb"),
            (b"a\r\r\n", b"a\r"),
            (b"a\r", b"a\r"),
            (b"\r", b"\r"),
        ] {
            let mut source: &[u8] = input;
            let mut lines = LineSource::new(&mut source, 8);
            let mut line = Vec::new();
            assert!(lines.next_line(&mut line).expect("one line"), "{input:?}");
            assert_eq!(line, expected, "{input:?}");
            assert!(!lines.next_line(&mut line).expect("input ends"), "{input:?}");
        }

        // That distinction decides the cap: eight payload bytes with a CRLF
        // ending are one capped line, while the same eight followed by a CR with
        // no LF after it are nine payload bytes and a real excess.
        let mut source: &[u8] = b"abcdefgh\r\n";
        let mut lines = LineSource::new(&mut source, 8);
        let mut line = Vec::new();
        assert!(lines.next_line(&mut line).expect("a capped payload fits"));
        assert_eq!(line, b"abcdefgh");

        let mut source: &[u8] = b"abcdefgh\r";
        let mut lines = LineSource::new(&mut source, 8);
        let mut line = Vec::new();
        assert!(matches!(lines.next_line(&mut line), Err(LineError::Limit)));
        assert_eq!(line, b"abcdefgh", "the excess is never appended");
    }

    #[test]
    fn whole_mode_adjacency_keeps_the_admitted_boundaries() {
        // A self-delimiting container may be followed by anything at all.
        let (code, stdout, stderr) = run_with(&["-i", "[0]"], b"[1][2]");
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "1\n2\n");
        assert!(stderr.is_empty());

        // A scalar is read first, so the failure is a selection error on the
        // scalar rather than a JSON syntax error.
        let (code, stdout, stderr) = run_with(&["-i", "[0]"], b"1[2]");
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stdout.is_empty());
        assert_eq!(stderr, "Index 0 in parent 1 is out of bounds\n");

        for input in [&b"true[2]"[..], b"[1]true", b"[1]1", b"[1]-2"] {
            let (code, _, stderr) = run_with(&["-i", "[0]"], input);
            assert_eq!(code, EXIT_RUNTIME, "{input:?}");
            assert!(
                stderr.starts_with("Index 0 in parent "),
                "{input:?} gave {stderr}"
            );
        }

        // Scalar neighbours that could have continued the token stay malformed.
        for input in [&b"01"[..], b"1-2", b"1true", b"truefalse"] {
            let (code, stdout, stderr) = run_with(&["-i", "[0]"], input);
            assert_eq!(code, EXIT_RUNTIME, "{input:?}");
            assert!(stdout.is_empty(), "{input:?}");
            assert_eq!(
                stderr, "Failed to deserialize the JSON data\n",
                "{input:?}"
            );
        }
    }

    #[test]
    fn unsupported_numbers_stay_distinct_from_malformed_json() {
        let fraction = "Failed to deserialize the JSON data: a fraction or an exponent is not an integer\n";
        let negative_zero = "Failed to deserialize the JSON data: -0 is not an integer\n";
        let past_range = "Failed to deserialize the JSON data: an integer past the i64 and u64 range\n";
        for (data, message) in [
            ("-0", negative_zero),
            ("-0 ", negative_zero),
            ("18446744073709551616", past_range),
            ("-9223372036854775809", past_range),
            ("1.0", fraction),
            ("1e0", fraction),
            ("-0.0", fraction),
            ("1e999", fraction),
        ] {
            let (code, stdout, stderr) = run_with(&["-i", "[0]"], data.as_bytes());
            assert_eq!(code, EXIT_RUNTIME, "{data}");
            assert!(stdout.is_empty(), "{data}");
            assert_eq!(stderr, message, "{data}");
        }

        // An incomplete token boundary is malformed input, not an unsupported
        // number, so it keeps the generic wording.
        for data in ["9.5.2", "1.0.0", "1.0true", "1e5e5"] {
            let (code, stdout, stderr) = run_with(&["-i", "[0]"], data.as_bytes());
            assert_eq!(code, EXIT_RUNTIME, "{data}");
            assert!(stdout.is_empty(), "{data}");
            assert_eq!(
                stderr, "Failed to deserialize the JSON data\n",
                "{data}"
            );
        }

        // Stream mode keeps the distinction, after the lines that already ran.
        let (code, stdout, stderr) = run_with(&["-si", "\"a\""], b"{\"a\":1}\n1.0\n");
        assert_eq!(code, EXIT_RUNTIME);
        assert_eq!(stdout, "1\n");
        assert_eq!(stderr, fraction);
    }

    #[test]
    fn the_node_budget_covers_a_whole_unit_and_resets_per_line() {
        // Each `[]` is one node, so the whole-unit ceiling is exact.
        let at_cap = "[]".repeat(json::MAX_NODES);
        let (code, stdout, stderr) = run_with(&["-i", "[:]"], at_cap.as_bytes());
        assert_eq!(code, EXIT_SUCCESS);
        assert!(stderr.is_empty());
        assert_eq!(stdout.matches("[]").count(), json::MAX_NODES);

        let over = format!("{}[]", "[]".repeat(json::MAX_NODES));
        let (code, stdout, stderr) = run_with(&["-i", "[:]"], over.as_bytes());
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stdout.is_empty());
        assert_eq!(stderr, "Failed to deserialize the JSON data\n");

        // Stream mode resets the budget per line: two lines that each fit but
        // together exceed the ceiling both succeed.
        let line = format!("[{}]", vec!["1"; 150_000].join(","));
        let input = format!("{line}\n{line}\n");
        let (code, stdout, stderr) = run_with(&["-si", "[0]"], input.as_bytes());
        assert_eq!(code, EXIT_SUCCESS);
        assert!(stderr.is_empty());
        assert_eq!(stdout, "1\n1\n");
    }

    #[test]
    fn query_caps_are_reported_before_any_data_is_read() {
        let long_inline = "a".repeat(MAX_QUERY_BYTES + 1);
        let (code, stdout, stderr) = run_with(&["-i", &long_inline], b"{}");
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stdout.is_empty());
        assert_eq!(
            stderr,
            "Query is longer than 16384 bytes\n"
        );

        let long_file = Scratch::new("long-query.txt", &vec![b'a'; MAX_QUERY_BYTES + 1]);
        let (code, _, stderr) = run_with(&["-q", &long_file.text()], b"{}");
        assert_eq!(code, EXIT_RUNTIME);
        assert_eq!(
            stderr,
            "Query is longer than 16384 bytes\n"
        );

        // Exactly 16 KiB of query is admitted: it parses, so the failure is the
        // selection's rather than a length refusal.
        let at_cap = format!("\"{}\"", "a".repeat(MAX_QUERY_BYTES - 2));
        assert_eq!(at_cap.len(), MAX_QUERY_BYTES);
        let (code, _, stderr) = run_with(&["-i", &at_cap], b"{}");
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stderr.starts_with("Key \"aaa"), "{stderr}");

        let units = "\"a\"".repeat(query::MAX_QUERY_UNITS + 1);
        let (code, _, stderr) = run_with(&["-i", &units], b"{}");
        assert_eq!(code, EXIT_RUNTIME);
        assert_eq!(
            stderr,
            "Query has more than 1024 steps and indices\n"
        );
    }

    #[test]
    fn validate_reads_a_file() {
        let valid = Scratch::new("validate-valid.json", br#"{"a":1}"#);
        let (code, stdout, stderr) = run_with(&["-v", &valid.text()], b"");
        assert_eq!(code, EXIT_SUCCESS);
        assert_eq!(stdout, "Valid JSON file or content\n");
        assert!(stderr.is_empty());

        let invalid = Scratch::new("validate-invalid.json", b"{");
        let (code, stdout, stderr) = run_with(&["-v", &invalid.text()], b"");
        assert_eq!(code, EXIT_RUNTIME);
        assert!(stdout.is_empty());
        assert_eq!(stderr, "Invalid JSON file or content\n");
    }

    #[test]
    fn runtime_failures_exit_one_and_usage_failures_exit_two() {
        let (code, _, _) = run_with(&["-i", "\"a\""], b"{}");
        assert_eq!(code, EXIT_RUNTIME);
        let (code, _, _) = run_with(&[], b"{}");
        assert_eq!(code, EXIT_USAGE);
        let (code, _, _) = run_with(&["-i", "\"a\""], b"{\"a\":1}");
        assert_eq!(code, EXIT_SUCCESS);
    }

    /// Run one invocation with an injected standard output.
    fn run_into(items: &[&str], input: &[u8], stdout: &mut dyn Write) -> (u8, String) {
        let mut stdin = std::io::Cursor::new(input.to_vec());
        let mut stderr = Vec::new();
        let code = run(
            items.iter().map(OsString::from),
            &mut stdin,
            stdout,
            &mut stderr,
        );
        (
            code,
            String::from_utf8(stderr).expect("stderr should be UTF-8"),
        )
    }

    /// A writer whose every write and flush fails with one fixed kind.
    struct Broken {
        kind: std::io::ErrorKind,
    }

    impl Broken {
        fn closed_pipe() -> Self {
            Self {
                kind: std::io::ErrorKind::BrokenPipe,
            }
        }

        fn full_device() -> Self {
            Self {
                kind: std::io::ErrorKind::Other,
            }
        }
    }

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(self.kind, "synthetic write failure"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::new(self.kind, "synthetic write failure"))
        }
    }

    /// A writer that accepts `allowed` bytes and then fails, recording what it
    /// took.
    struct Quota {
        allowed: usize,
        seen: Vec<u8>,
    }

    impl Write for Quota {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.seen.len() >= self.allowed {
                return Err(std::io::Error::other("quota exhausted"));
            }
            let room = self.allowed - self.seen.len();
            let take = room.min(bytes.len());
            self.seen.extend_from_slice(&bytes[..take]);
            Ok(take)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_closed_stdout_pipe_completes_the_run() {
        let cases: [(&[&str], &[u8]); 6] = [
            (&["-i", "\"a\""], br#"{"a":1}"#),
            (&["-si", "\"a\""], b"{\"a\":1}\n{\"a\":2}\n"),
            (&["-v"], b"{}"),
            (&["-vs"], b"1\n2\n"),
            (&["--version"], b""),
            (&["--help"], b""),
        ];
        for (items, input) in cases {
            let mut stdout = Broken::closed_pipe();
            let (code, stderr) = run_into(items, input, &mut stdout);
            assert_eq!(code, EXIT_SUCCESS, "{items:?}");
            assert!(stderr.is_empty(), "{items:?} wrote {stderr:?}");
        }
    }

    #[test]
    fn other_stdout_failures_are_runtime_failures() {
        let cases: [(&[&str], &[u8]); 4] = [
            (&["-i", "\"a\""], br#"{"a":1}"#),
            (&["-si", "\"a\""], b"{\"a\":1}\n"),
            (&["-v"], b"{}"),
            (&["--version"], b""),
        ];
        for (items, input) in cases {
            let mut stdout = Broken::full_device();
            let (code, stderr) = run_into(items, input, &mut stdout);
            assert_eq!(code, EXIT_RUNTIME, "{items:?}");
            // The platform's own error text is what the diagnostic carries.
            assert_eq!(
                stderr,
                format!("{WRITE_FAILED}: synthetic write failure\n"),
                "{items:?}"
            );
        }
    }

    #[test]
    fn stream_mode_stops_at_the_first_output_failure() {
        let mut stdout = Quota {
            allowed: 2,
            seen: Vec::new(),
        };
        let (code, stderr) = run_into(&["-si", "\"a\""], b"{\"a\":1}\n{\"a\":2}\n", &mut stdout);
        assert_eq!(code, EXIT_RUNTIME);
        assert_eq!(stderr, format!("{WRITE_FAILED}: quota exhausted\n"));
        assert_eq!(
            String::from_utf8_lossy(&stdout.seen),
            "1\n",
            "the second line is never written"
        );
    }
}
