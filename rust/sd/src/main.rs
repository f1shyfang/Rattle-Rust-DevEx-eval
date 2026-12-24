#![forbid(unsafe_code)]

//! `sd` — a streamlined find-and-replace command line tool.
//!
//! The binary is a thin front end: argument parsing, diagnostics, streaming and
//! file handling live here, while the matching rules live in the pure [`replace`]
//! (literal) and [`regex`] (bounded regular expression) modules. Everything is
//! byte oriented, so input is never validated as text; only `FIND` and
//! `REPLACE_WITH` must be UTF-8.

mod regex;
mod replace;

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const VERSION: &str = "sd 1.0.0\n";

const HELP_SHORT: &str = r#"sd v1.0.0

Usage: sd [OPTIONS] <FIND> <REPLACE_WITH> [FILES]...

Arguments:
  <FIND>          The regexp or string (if using `-F`) to search for
  <REPLACE_WITH>  What to replace each match with. Unless in string mode, you may use captured
                  values like $1, $2, etc
  [FILES]...      The path to file(s). This is optional - sd can also read from STDIN

Options:
  -p, --preview                   Display changes in a human reviewable format (the specifics of the
                                  format are likely to change in the future)
  -F, --fixed-strings             Treat FIND and REPLACE_WITH args as literal strings
  -n, --max-replacements <LIMIT>  Limit the number of replacements that can occur per file. 0
                                  indicates unlimited replacements [default: 0]
  -f, --flags <FLAGS>             Regex flags. May be combined (like `-f mc`).
  -A, --across                    Process each input as a whole rather than line by line. This
                                  allows patterns to match across line boundaries but uses more
                                  memory and prevents streaming
  -h, --help                      Print help (see more with '--help')
  -V, --version                   Print version
"#;

const HELP_LONG: &str = concat!(
    r#"sd v1.0.0

Usage: sd [OPTIONS] <FIND> <REPLACE_WITH> [FILES]...

Arguments:
  <FIND>
          The regexp or string (if using `-F`) to search for

  <REPLACE_WITH>
          What to replace each match with. Unless in string mode, you may use captured values like
          $1, $2, etc

  [FILES]...
          The path to file(s). This is optional - sd can also read from STDIN.
"#,
    "          \n",
    r#"          Note: sd modifies files in-place by default. See documentation for examples.

Options:
  -p, --preview
          Display changes in a human reviewable format (the specifics of the format are likely to
          change in the future)

  -F, --fixed-strings
          Treat FIND and REPLACE_WITH args as literal strings

  -n, --max-replacements <LIMIT>
          Limit the number of replacements that can occur per file. 0 indicates unlimited
          replacements
"#,
    "          \n",
    r#"          [default: 0]

  -f, --flags <FLAGS>
          Regex flags. May be combined (like `-f mc`).
"#,
    "          \n",
    r#"          c - case-sensitive
"#,
    "          \n",
    r#"          e - disable multi-line matching
"#,
    "          \n",
    r#"          i - case-insensitive
"#,
    "          \n",
    r#"          m - multi-line matching
"#,
    "          \n",
    r#"          s - make `.` match newlines
"#,
    "          \n",
    r#"          w - match full words only

  -A, --across
          Process each input as a whole rather than line by line. This allows patterns to match
          across line boundaries but uses more memory and prevents streaming

  -h, --help
          Print help (see a summary with '-h')

  -V, --version
          Print version
"#,
);

/// Usage line used by every diagnostic that reports the whole command shape.
const USAGE: &str = "sd [OPTIONS] <FIND> <REPLACE_WITH> [FILES]...";

/// Refusal for a literal find that was given `-f/--flags`.
const FIXED_FLAGS: &str =
    "this build of sd does not run -f/--flags with -F/--fixed-strings: a literal find has no flags";

/// A diagnostic rendered for stderr, already newline terminated.
type Message = Vec<u8>;

/// The error text for a single input: no path prefix and no newline.
type Detail = Vec<u8>;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let command = match Parser::new(args).run() {
        Ok(command) => command,
        Err(message) => {
            emit(&mut io::stderr(), message.as_bytes());
            return ExitCode::from(2);
        }
    };

    match command {
        Command::HelpShort => {
            emit(&mut io::stdout(), HELP_SHORT.as_bytes());
            ExitCode::SUCCESS
        }
        Command::HelpLong => {
            emit(&mut io::stdout(), HELP_LONG.as_bytes());
            ExitCode::SUCCESS
        }
        Command::Version => {
            emit(&mut io::stdout(), VERSION.as_bytes());
            ExitCode::SUCCESS
        }
        Command::Run(options) => {
            // Flags, pattern and template are all settled before a single path
            // is resolved, read or previewed, so a rejected invocation cannot
            // touch the file system or print half a result.
            let prepared = match prepare(&options) {
                Ok(prepared) => prepared,
                Err(message) => {
                    emit(&mut io::stderr(), &message);
                    return ExitCode::from(1);
                }
            };
            match run(&options, &prepared) {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => {
                    emit(&mut io::stderr(), &message);
                    ExitCode::from(1)
                }
            }
        }
    }
}

fn emit(writer: &mut dyn Write, bytes: &[u8]) {
    writer.write_all(bytes).ok();
    writer.flush().ok();
}

struct Options {
    find: String,
    replacement: String,
    files: Vec<OsString>,
    preview: bool,
    literal: bool,
    across: bool,
    limit: u64,
    limit_seen: bool,
    flags: Vec<u8>,
    flags_seen: bool,
}

impl Options {
    fn new() -> Options {
        Options {
            find: String::new(),
            replacement: String::new(),
            files: Vec::new(),
            preview: false,
            literal: false,
            across: false,
            limit: 0,
            limit_seen: false,
            flags: Vec::new(),
            flags_seen: false,
        }
    }
}

enum Command {
    Run(Options),
    HelpShort,
    HelpLong,
    Version,
}

/// Options that require a value.
#[derive(Clone, Copy)]
enum ValueOption {
    MaxReplacements,
    Flags,
}

impl ValueOption {
    fn display(self) -> &'static str {
        match self {
            ValueOption::MaxReplacements => "--max-replacements <LIMIT>",
            ValueOption::Flags => "--flags <FLAGS>",
        }
    }
}

enum Flow {
    Continue,
    HelpShort,
    HelpLong,
    Version,
}

/// Hand rolled parser.
///
/// It accepts options before, between and after the positional arguments, short
/// flag bundles, attached short values (`-n3`, `-n=3`, `-fms`, `-f=ms`) and long
/// values (`--max-replacements=3`, `--max-replacements 3`), plus `--` as the end
/// of option parsing.
struct Parser {
    args: Vec<OsString>,
    index: usize,
    options: Options,
    positional: usize,
    trailing: bool,
    pending: Option<ValueOption>,
    duplicate: Option<&'static str>,
    provided: Vec<&'static str>,
}

impl Parser {
    fn new(args: Vec<OsString>) -> Parser {
        Parser {
            args,
            index: 0,
            options: Options::new(),
            positional: 0,
            trailing: false,
            pending: None,
            duplicate: None,
            provided: Vec::new(),
        }
    }

    fn run(mut self) -> Result<Command, String> {
        while self.index < self.args.len() {
            let token = self.args[self.index].clone();
            self.index += 1;
            let missing = self.pending.take();
            let flow = self.token(&token)?;
            match flow {
                Flow::Continue => {}
                Flow::HelpShort => return Ok(Command::HelpShort),
                Flow::HelpLong => return Ok(Command::HelpLong),
                Flow::Version => return Ok(Command::Version),
            }
            // A token that parsed cleanly leaves an earlier option without its
            // value; a token that fails keeps its own diagnostic instead.
            if let Some(option) = missing {
                return Err(empty_value(option));
            }
        }
        if let Some(option) = self.pending {
            return Err(empty_value(option));
        }

        let mut missing = Vec::new();
        if self.positional < 1 {
            missing.push("<FIND>");
        }
        if self.positional < 2 {
            missing.push("<REPLACE_WITH>");
        }
        if !missing.is_empty() {
            return Err(missing_required(&missing, &self.provided));
        }
        if let Some(display) = self.duplicate {
            return Err(duplicate_argument(display));
        }
        Ok(Command::Run(self.options))
    }

    fn token(&mut self, token: &OsStr) -> Result<Flow, String> {
        let bytes = token.as_bytes();
        if self.trailing || !looks_like_flag(bytes) {
            return self.positional(token);
        }
        if bytes == b"--" {
            self.trailing = true;
            return Ok(Flow::Continue);
        }
        if bytes.starts_with(b"--") {
            self.long(&bytes[2..])
        } else {
            self.short(bytes)
        }
    }

    fn positional(&mut self, token: &OsStr) -> Result<Flow, String> {
        let bytes = token.as_bytes();
        match self.positional {
            0 => self.options.find = utf8(bytes)?,
            1 => self.options.replacement = utf8(bytes)?,
            _ => self.options.files.push(token.to_os_string()),
        }
        self.positional += 1;
        Ok(Flow::Continue)
    }

    fn long(&mut self, body: &[u8]) -> Result<Flow, String> {
        let (name, attached) = match body.iter().position(|byte| *byte == b'=') {
            Some(split) => (&body[..split], Some(&body[split + 1..])),
            None => (body, None),
        };
        match name {
            b"preview" => {
                self.repeat(self.options.preview, "--preview");
                self.flag(attached, "--preview", |options| options.preview = true)
            }
            // `--string-mode` is the historical spelling of the same option, so
            // every diagnostic names it `--fixed-strings`.
            b"fixed-strings" | b"string-mode" => {
                self.repeat(self.options.literal, "--fixed-strings");
                self.flag(attached, "--fixed-strings", |options| {
                    options.literal = true
                })
            }
            b"across" => {
                self.repeat(self.options.across, "--across");
                self.flag(attached, "--across", |options| options.across = true)
            }
            b"max-replacements" => self.value(attached, ValueOption::MaxReplacements),
            b"flags" => self.value(attached, ValueOption::Flags),
            b"help" => {
                if let Some(value) = attached {
                    return Err(unexpected_value(value, "--help"));
                }
                Ok(Flow::HelpLong)
            }
            b"version" => {
                if let Some(value) = attached {
                    return Err(unexpected_value(value, "--version"));
                }
                Ok(Flow::Version)
            }
            _ => Err(unknown_argument(&format!(
                "--{}",
                String::from_utf8_lossy(name)
            ))),
        }
    }

    fn short(&mut self, bytes: &[u8]) -> Result<Flow, String> {
        let mut index = 1;
        while index < bytes.len() {
            let byte = bytes[index];
            index += 1;
            match byte {
                b'p' => {
                    self.repeat(self.options.preview, "--preview");
                    self.options.preview = true;
                }
                b'F' | b's' => {
                    self.repeat(self.options.literal, "--fixed-strings");
                    self.options.literal = true;
                }
                b'A' => {
                    self.repeat(self.options.across, "--across");
                    self.options.across = true;
                }
                b'h' => return Ok(Flow::HelpShort),
                b'V' => return Ok(Flow::Version),
                b'n' | b'f' => {
                    let option = if byte == b'n' {
                        ValueOption::MaxReplacements
                    } else {
                        ValueOption::Flags
                    };
                    let rest = &bytes[index..];
                    let attached = if rest.is_empty() {
                        None
                    } else if rest[0] == b'=' {
                        Some(&rest[1..])
                    } else {
                        Some(rest)
                    };
                    return self.value(attached, option);
                }
                _ => {
                    return Err(unknown_argument(&format!(
                        "-{}",
                        String::from_utf8_lossy(&[byte])
                    )))
                }
            }
        }
        Ok(Flow::Continue)
    }

    /// Records another occurrence of a single-use option.
    ///
    /// The first repeat is remembered and reported after parsing, so a syntax
    /// error or `--help` still wins, and only one option is ever named.
    fn repeat(&mut self, seen: bool, display: &'static str) {
        if seen && self.duplicate.is_none() {
            self.duplicate = Some(display);
        }
    }

    fn flag(
        &mut self,
        attached: Option<&[u8]>,
        display: &str,
        set: impl FnOnce(&mut Options),
    ) -> Result<Flow, String> {
        if let Some(value) = attached {
            return Err(unexpected_value(value, display));
        }
        set(&mut self.options);
        Ok(Flow::Continue)
    }

    fn value(&mut self, attached: Option<&[u8]>, option: ValueOption) -> Result<Flow, String> {
        let value: OsString = match attached {
            Some(bytes) => OsStr::from_bytes(bytes).to_os_string(),
            None => {
                let candidate = self.args.get(self.index);
                match candidate {
                    Some(next) if !looks_like_flag(next.as_bytes()) => {
                        self.index += 1;
                        next.clone()
                    }
                    // Leave the token for the next iteration: it is parsed as a
                    // flag, and only a clean parse reports the missing value.
                    _ => {
                        self.pending = Some(option);
                        return Ok(Flow::Continue);
                    }
                }
            }
        };
        self.apply_value(option, &value)?;
        Ok(Flow::Continue)
    }

    fn apply_value(&mut self, option: ValueOption, value: &OsStr) -> Result<(), String> {
        let text = utf8(value.as_bytes())?;
        match option {
            ValueOption::MaxReplacements => {
                self.repeat(self.options.limit_seen, "--max-replacements <LIMIT>");
                let limit = text
                    .parse::<u64>()
                    .map_err(|error| invalid_value(&text, option.display(), &error.to_string()))?;
                self.options.limit = limit;
                self.options.limit_seen = true;
            }
            ValueOption::Flags => {
                self.repeat(self.options.flags_seen, "--flags <FLAGS>");
                self.options.flags = text.into_bytes();
                self.options.flags_seen = true;
            }
        }
        self.provided.push(option.display());
        Ok(())
    }
}

fn looks_like_flag(bytes: &[u8]) -> bool {
    bytes.len() > 1 && bytes[0] == b'-'
}

fn utf8(bytes: &[u8]) -> Result<String, String> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text.to_string()),
        Err(_) => Err(invalid_utf8()),
    }
}

fn with_usage(message: &str, usage: &str) -> String {
    format!("error: {message}\n\nUsage: {usage}\n\nFor more information, try '--help'.\n")
}

fn without_usage(message: &str) -> String {
    format!("error: {message}\n\nFor more information, try '--help'.\n")
}

fn unknown_argument(display: &str) -> String {
    with_usage(
        &format!(
            "unexpected argument '{display}' found\n\n  tip: to pass '{display}' as a value, use '-- {display}'"
        ),
        USAGE,
    )
}

fn unexpected_value(value: &[u8], display: &str) -> String {
    with_usage(
        &format!(
            "unexpected value '{}' for '{display}' found; no more were expected",
            String::from_utf8_lossy(value)
        ),
        &format!("sd {display} <FIND> <REPLACE_WITH> [FILES]..."),
    )
}

fn duplicate_argument(display: &str) -> String {
    with_usage(
        &format!("the argument '{display}' cannot be used multiple times"),
        USAGE,
    )
}

fn empty_value(option: ValueOption) -> String {
    without_usage(&format!(
        "a value is required for '{}' but none was supplied",
        option.display()
    ))
}

fn invalid_value(value: &str, display: &str, reason: &str) -> String {
    without_usage(&format!(
        "invalid value '{value}' for '{display}': {reason}"
    ))
}

fn invalid_utf8() -> String {
    with_usage("invalid UTF-8 was detected in one or more arguments", USAGE)
}

/// Builds the missing-argument report.
///
/// Options that were given values appear in the usage line, in the order they
/// were parsed, which is how the reference implementation renders the shape of
/// the command it was given.
fn missing_required(names: &[&str], provided: &[&'static str]) -> String {
    let mut message = String::from("the following required arguments were not provided:");
    for name in names {
        message.push_str("\n  ");
        message.push_str(name);
    }
    let mut usage = String::from("sd");
    for option in provided {
        usage.push(' ');
        usage.push_str(option);
    }
    usage.push_str(" <FIND> <REPLACE_WITH> [FILES]...");
    with_usage(&message, &usage)
}

/// Everything needed to transform a unit, prepared before any I/O.
struct Prepared {
    matcher: Matcher,
    limit: u64,
}

impl Prepared {
    fn replace_into(&self, out: &mut Vec<u8>, input: &[u8]) -> Result<u64, Detail> {
        self.matcher.replace_into(out, input, self.limit)
    }

    /// The per-unit input cap, present only for regular expressions.
    fn unit_cap(&self) -> Option<usize> {
        self.matcher.unit_cap()
    }
}

// The regex variant is much larger than the literal one, which is fine: one
// matcher exists per run and the extra bytes are a few hundred.
#[allow(clippy::large_enum_variant)]
enum Matcher {
    Literal {
        find: Vec<u8>,
        replacement: Vec<u8>,
    },
    Regex {
        regex: regex::Regex,
        template: regex::Template,
    },
}

impl Matcher {
    fn replace_into(&self, out: &mut Vec<u8>, input: &[u8], limit: u64) -> Result<u64, Detail> {
        match self {
            Matcher::Literal { find, replacement } => {
                Ok(replace::replace_into(out, input, find, replacement, limit))
            }
            Matcher::Regex { regex, template } => regex.replace_into(out, input, template, limit),
        }
    }

    fn unit_cap(&self) -> Option<usize> {
        match self {
            Matcher::Literal { .. } => None,
            Matcher::Regex { .. } => Some(regex::MAX_UNIT),
        }
    }
}

/// Settles flags, pattern and template.
///
/// Every refusal happens here, before a path is resolved, opened or previewed.
/// A literal find has no flags at all, so a fixed invocation that carries any
/// `-f/--flags` value is refused before the flag bytes are read; otherwise the
/// bytes are validated. Fixed mode then keeps literal matching and a literal
/// replacement, so no template rules apply.
fn prepare(options: &Options) -> Result<Prepared, Message> {
    if options.literal && options.flags_seen {
        return Err(join(&[b"error: ", FIXED_FLAGS.as_bytes(), b"\n"]));
    }
    let flags = regex::parse_flags(&options.flags)?;
    if options.literal {
        return Ok(Prepared {
            matcher: Matcher::Literal {
                find: options.find.as_bytes().to_vec(),
                replacement: options.replacement.as_bytes().to_vec(),
            },
            limit: options.limit,
        });
    }
    let regex = regex::Regex::compile(options.find.as_bytes(), flags)?;
    let template = regex.template(options.replacement.as_bytes())?;
    Ok(Prepared {
        matcher: Matcher::Regex { regex, template },
        limit: options.limit,
    })
}

/// Runs the requested transformation.
///
/// An `Err` carries the message printed to stderr, which turns into exit
/// status 1. Per-file in-place failures never stop the run: they are collected
/// and reported together once every input has been attempted.
fn run(options: &Options, prepared: &Prepared) -> Result<(), Message> {
    if options.files.is_empty() {
        return run_stdin(options, prepared);
    }

    // Preflight: no path is touched before every path is known to exist.
    for path in &options.files {
        if !Path::new(path).exists() {
            return Err(join(&[b"error: invalid path: ", path.as_bytes(), b"\n"]));
        }
    }

    if options.preview {
        return preview(options, prepared);
    }
    if options.across {
        return commit_across(options, prepared);
    }
    commit_lines(options, prepared)
}

fn run_stdin(options: &Options, prepared: &Prepared) -> Result<(), Message> {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let stdout = io::stdout();
    let mut output = BufWriter::new(stdout.lock());
    let result = if options.across {
        transform_stream(&mut input, &mut output, prepared)
    } else {
        transform_lines(&mut input, &mut output, prepared)
    };
    output
        .flush()
        .map_err(|error| detail_message(&io_detail(&error)))?;
    result.map_err(|detail| detail_message(&detail))
}

fn detail_message(detail: &[u8]) -> Message {
    join(&[b"error: ", detail, b"\n"])
}

fn preview(options: &Options, prepared: &Prepared) -> Result<(), Message> {
    let multiple = options.files.len() > 1;
    let stdout = io::stdout();
    let mut output = BufWriter::new(stdout.lock());

    // Across mode reads every source before it can show anything, so a failed
    // read or a refused aggregate leaves stdout empty instead of half a
    // preview, and no heading is printed before the reads succeed.
    if options.across {
        for source in read_sources(options, prepared)? {
            if multiple {
                heading(&mut output, &source.path).map_err(|error| detail_message(&io_detail(&error)))?;
            }
            write_result(&mut output, &source.data, prepared)
                .map_err(|detail| detail_message(&detail))?;
        }
        return output
            .flush()
            .map_err(|error| detail_message(&io_detail(&error)));
    }

    for path in &options.files {
        if multiple {
            heading(&mut output, path).map_err(|error| detail_message(&io_detail(&error)))?;
        }
        let file = File::open(path).map_err(|error| path_message(path.as_os_str(), &error))?;
        let mut reader = BufReader::new(file);
        transform_lines(&mut reader, &mut output, prepared)
            .map_err(|detail| detail_message(&detail))?;
    }
    output
        .flush()
        .map_err(|error| detail_message(&io_detail(&error)))
}

/// Writes one preview heading.
///
/// The name is displayed with lossy UTF-8 conversion, so a path holding
/// malformed bytes stays printable; the file itself is still opened through its
/// raw byte path.
fn heading(output: &mut dyn Write, path: &OsStr) -> io::Result<()> {
    let name = String::from_utf8_lossy(path.as_bytes());
    output.write_all(b"----- FILE ")?;
    output.write_all(name.as_bytes())?;
    output.write_all(b" -----\n")
}

/// Writes the transformed contents of a whole input to `output`.
fn write_result(output: &mut dyn Write, data: &[u8], prepared: &Prepared) -> Result<(), Detail> {
    let mut out = Vec::new();
    prepared.replace_into(&mut out, data)?;
    output.write_all(&out).map_err(|error| io_detail(&error))
}

/// One input's original bytes, read before anything is written.
struct Source {
    path: OsString,
    data: Vec<u8>,
}

/// Reads every input up front, duplicates included.
///
/// This happens before any output or commit, so a failure here is reported as a
/// bare error with no path prefix and no per-file aggregation, and no input is
/// modified.
fn read_sources(options: &Options, prepared: &Prepared) -> Result<Vec<Source>, Message> {
    let mut aggregate = 0usize;
    let mut sources = Vec::with_capacity(options.files.len());
    for path in &options.files {
        let file = File::open(path).map_err(|error| detail_message(&io_detail(&error)))?;
        let mut reader = BufReader::new(file);
        let data =
            read_unit(&mut reader, prepared, &mut aggregate).map_err(|detail| detail_message(&detail))?;
        sources.push(Source {
            path: path.clone(),
            data,
        });
    }
    Ok(sources)
}

fn commit_across(options: &Options, prepared: &Prepared) -> Result<(), Message> {
    let sources = read_sources(options, prepared)?;
    let mut errors = Vec::new();
    for source in &sources {
        if let Err(error) = commit_bytes(&source.path, &source.data, prepared) {
            errors.push(error);
        }
    }
    report(errors)
}

fn commit_lines(options: &Options, prepared: &Prepared) -> Result<(), Message> {
    let mut errors = Vec::new();
    for path in &options.files {
        if let Err(error) = commit_lines_one(path, prepared) {
            errors.push(error);
        }
    }
    report(errors)
}

fn transform_stream(
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    prepared: &Prepared,
) -> Result<(), Detail> {
    let mut aggregate = 0usize;
    let data = read_unit(input, prepared, &mut aggregate)?;
    write_result(output, &data, prepared)
}

/// Outcome of one bounded line read.
enum Line {
    /// End of input.
    End,
    /// One complete line, LF included.
    Read,
    /// The line is longer than the unit cap allows.
    TooLong,
}

/// Reads one line, checking the unit cap before every append.
///
/// Only the regex mode passes a cap; literal mode keeps reading without one, as
/// it always has.
fn read_line(input: &mut dyn BufRead, line: &mut Vec<u8>, cap: Option<usize>) -> Result<Line, Detail> {
    let mut any = false;
    loop {
        let take;
        let terminated;
        {
            let buffer = match input.fill_buf() {
                Ok(buffer) => buffer,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(io_detail(&error)),
            };
            if buffer.is_empty() {
                return Ok(if any { Line::Read } else { Line::End });
            }
            match buffer.iter().position(|byte| *byte == b'\n') {
                Some(offset) => {
                    take = offset + 1;
                    terminated = true;
                    if let Some(cap) = cap {
                        // The LF is not part of the unit, so only the content
                        // counts against the cap.
                        if line.len().saturating_add(offset) > cap {
                            return Ok(Line::TooLong);
                        }
                    }
                }
                None => {
                    take = buffer.len();
                    terminated = false;
                    if let Some(cap) = cap {
                        if line.len().saturating_add(take) > cap {
                            return Ok(Line::TooLong);
                        }
                    }
                }
            }
            line.extend_from_slice(&buffer[..take]);
        }
        input.consume(take);
        any = true;
        if terminated {
            return Ok(Line::Read);
        }
    }
}

/// Reads one whole input unit, checking both caps before every append.
fn read_unit(
    input: &mut dyn BufRead,
    prepared: &Prepared,
    aggregate: &mut usize,
) -> Result<Vec<u8>, Detail> {
    let cap = prepared.unit_cap();
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = match input.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(io_detail(&error)),
        };
        if cap.is_some() {
            if data.len().saturating_add(read) > regex::MAX_UNIT {
                return Err(regex::UNIT_LIMIT.as_bytes().to_vec());
            }
            if aggregate.saturating_add(read) > regex::MAX_AGGREGATE {
                return Err(regex::AGGREGATE_LIMIT.as_bytes().to_vec());
            }
        }
        data.extend_from_slice(&chunk[..read]);
    }
    if cap.is_some() {
        *aggregate = aggregate.saturating_add(data.len());
    }
    Ok(data)
}

fn transform_lines(
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    prepared: &Prepared,
) -> Result<(), Detail> {
    let cap = prepared.unit_cap();
    let mut line = Vec::new();
    let mut out = Vec::new();
    loop {
        line.clear();
        match read_line(input, &mut line, cap)? {
            Line::End => {
                // End of input: no trailing line is invented, so empty input and
                // input ending in LF produce no extra output line.
                return Ok(());
            }
            Line::TooLong => return Err(regex::UNIT_LIMIT.as_bytes().to_vec()),
            Line::Read => {}
        }
        let terminated = line.last() == Some(&b'\n');
        let content = if terminated {
            &line[..line.len() - 1]
        } else {
            &line[..]
        };
        out.clear();
        prepared.replace_into(&mut out, content)?;
        output.write_all(&out).map_err(|error| io_detail(&error))?;
        if terminated {
            output.write_all(b"\n").map_err(|error| io_detail(&error))?;
        }
        // Each completed line reaches the destination before more input is read.
        output.flush().map_err(|error| io_detail(&error))?;
    }
}

fn commit_lines_one(path: &OsStr, prepared: &Prepared) -> Result<(), FileError> {
    // The source is opened before the temp file is created, so an input that
    // cannot be read leaves nothing behind.
    let file = File::open(path).map_err(|error| FileError::io(path, &error))?;
    let mut reader = BufReader::new(file);
    let target = resolve(Path::new(path)).map_err(|error| FileError::io(path, &error))?;
    with_temp_file(&target, |writer| {
        transform_lines(&mut reader, writer, prepared)
    })
    .map_err(|detail| FileError::new(path, detail))
}

fn commit_bytes(path: &OsStr, data: &[u8], prepared: &Prepared) -> Result<(), FileError> {
    // The new content is computed before the temp file exists, so a refused
    // unit leaves the input untouched and no temp file behind.
    let mut out = Vec::new();
    prepared
        .replace_into(&mut out, data)
        .map_err(|detail| FileError::new(path, detail))?;
    let target = resolve(Path::new(path)).map_err(|error| FileError::io(path, &error))?;
    with_temp_file(&target, |writer| {
        writer.write_all(&out).map_err(|error| io_detail(&error))
    })
    .map_err(|detail| FileError::new(path, detail))
}

/// Follows symlinks so the link itself survives; the canonical target is the
/// file that gets replaced.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => fs::canonicalize(path),
        Ok(_) => Ok(path.to_path_buf()),
        Err(error) => Err(error),
    }
}

/// A failure attributed to one input.
///
/// The path is the argument exactly as it was written, so the report names the
/// input rather than a resolved or temporary path.
struct FileError {
    path: OsString,
    detail: Detail,
}

impl FileError {
    fn new(path: &OsStr, detail: Detail) -> FileError {
        FileError {
            path: path.to_os_string(),
            detail,
        }
    }

    fn io(path: &OsStr, error: &io::Error) -> FileError {
        FileError::new(path, io_detail(error))
    }
}

/// Folds every per-file failure into the single report printed once.
///
/// The header is followed by one four-space-indented `path: detail` line per
/// failure, and the report closes with exactly one blank line so the last
/// listed input is not flush against whatever follows on the terminal.
fn report(errors: Vec<FileError>) -> Result<(), Message> {
    if errors.is_empty() {
        return Ok(());
    }
    let mut message = b"error: Failed processing some inputs\n".to_vec();
    for error in &errors {
        message.extend_from_slice(b"    ");
        message.extend_from_slice(error.path.as_bytes());
        message.extend_from_slice(b": ");
        message.extend_from_slice(&error.detail);
        message.push(b'\n');
    }
    message.push(b'\n');
    Err(message)
}

/// Writes `body` into a fresh sibling temp file and moves it over `target`.
fn with_temp_file(
    target: &Path,
    body: impl FnOnce(&mut BufWriter<File>) -> Result<(), Detail>,
) -> Result<(), Detail> {
    let permissions = fs::metadata(target)
        .map(|metadata| metadata.permissions())
        .ok();
    let (temp_path, temp_file) = create_temp(target)?;
    let mut writer = BufWriter::new(temp_file);
    let result = (|| {
        body(&mut writer)?;
        writer.flush().map_err(|error| io_detail(&error))
    })();

    let file = match writer.into_inner() {
        Ok(file) => file,
        Err(_) => {
            // A buffered write failed, so the recorded detail already says why.
            let _ = fs::remove_file(&temp_path);
            return Err(result.err().unwrap_or_else(|| temp_message(&temp_path)));
        }
    };
    if result.is_ok() {
        // Best effort: keep the source mode via the open descriptor.
        if let Some(permissions) = permissions {
            let _ = file.set_permissions(permissions);
        }
    }
    drop(file);

    if let Err(detail) = result {
        let _ = fs::remove_file(&temp_path);
        return Err(detail);
    }
    match fs::rename(&temp_path, target) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&temp_path);
            Err(io_detail(&error))
        }
    }
}

/// Picks a never seen sibling name for the temp file, created exclusively with
/// mode 0600 so the new content is private until the rename publishes it.
fn create_temp(target: &Path) -> Result<(PathBuf, File), Detail> {
    let parent = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let name = target
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| OsString::from("sd"));
    let pid = std::process::id();
    for attempt in 0..1024u32 {
        let mut candidate = OsString::from(".");
        candidate.push(&name);
        candidate.push(format!(".sd-{pid}-{attempt}.tmp"));
        let path = parent.join(candidate);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io_detail(&error)),
        }
    }
    Err(join(&[
        b"cannot create a temporary file next to ",
        target.as_os_str().as_bytes(),
    ]))
}

/// Detail for a temp file that could not be finalized for an unknown reason.
fn temp_message(temp_path: &Path) -> Detail {
    join(&[
        b"cannot finalize the temporary file ",
        temp_path.as_os_str().as_bytes(),
    ])
}

fn io_detail(error: &io::Error) -> Detail {
    error.to_string().into_bytes()
}

fn path_message(path: &OsStr, error: &io::Error) -> Message {
    let detail = io_detail(error);
    join(&[b"error: ", path.as_bytes(), b": ", &detail[..], b"\n"])
}

fn join(parts: &[&[u8]]) -> Vec<u8> {
    let mut message = Vec::new();
    for part in parts {
        message.extend_from_slice(part);
    }
    message
}

#[cfg(test)]
mod tests {
    use super::{
        missing_required, prepare, report, FileError, Options, Parser,
    };
    use std::ffi::{OsStr, OsString};

    #[test]
    fn grouped_report_ends_with_one_blank_line() {
        let errors = vec![
            FileError::new(OsStr::new("d1"), b"Is a directory (os error 21)".to_vec()),
            FileError::new(
                OsStr::new("ro/r1.txt"),
                b"Permission denied (os error 13)".to_vec(),
            ),
        ];
        let message = report(errors).expect_err("a failed input is reported");
        assert_eq!(
            String::from_utf8(message).expect("the report is ASCII"),
            "error: Failed processing some inputs\n    d1: Is a directory (os error 21)\n    ro/r1.txt: Permission denied (os error 13)\n\n"
        );
    }

    /// The refusal a literal find that carries `-f/--flags` produces.
    const FIXED_FLAGS_ERROR: &str = "error: this build of sd does not run -f/--flags with -F/--fixed-strings: a literal find has no flags\n";

    fn parse_error(args: &[&str]) -> String {
        match parse(args) {
            Ok(_) => panic!("expected {args:?} to be refused"),
            Err(message) => message,
        }
    }

    fn prepare_error(options: &Options) -> String {
        match prepare(options) {
            Ok(_) => panic!("expected a refusal"),
            Err(message) => String::from_utf8(message).expect("ASCII diagnostic"),
        }
    }

    fn parse(args: &[&str]) -> Result<Options, String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        match Parser::new(args).run()? {
            super::Command::Run(options) => Ok(options),
            _ => Err("not a run".to_string()),
        }
    }

    #[test]
    fn flags_are_parsed_in_every_form() {
        assert_eq!(parse(&["-fms", "a", "b"]).expect("valid").flags, b"ms");
        assert_eq!(parse(&["-f", "ms", "a", "b"]).expect("valid").flags, b"ms");
        assert_eq!(parse(&["-f=ms", "a", "b"]).expect("valid").flags, b"ms");
        assert_eq!(parse(&["--flags", "ms", "a", "b"]).expect("valid").flags, b"ms");
        assert_eq!(parse(&["--flags=ms", "a", "b"]).expect("valid").flags, b"ms");
    }

    #[test]
    fn repeated_flags_are_a_usage_error() {
        let message = parse_error(&["-fc", "-fs", "a", "b"]);
        assert_eq!(
            message,
            "error: the argument '--flags <FLAGS>' cannot be used multiple times\n\nUsage: sd [OPTIONS] <FIND> <REPLACE_WITH> [FILES]...\n\nFor more information, try '--help'.\n"
        );
    }

    #[test]
    fn missing_arguments_name_the_provided_options() {
        let message = parse_error(&["-f", ""]);
        assert_eq!(
            message,
            "error: the following required arguments were not provided:\n  <FIND>\n  <REPLACE_WITH>\n\nUsage: sd --flags <FLAGS> <FIND> <REPLACE_WITH> [FILES]...\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            missing_required(&["<FIND>", "<REPLACE_WITH>"], &[]),
            "error: the following required arguments were not provided:\n  <FIND>\n  <REPLACE_WITH>\n\nUsage: sd <FIND> <REPLACE_WITH> [FILES]...\n\nFor more information, try '--help'.\n"
        );
    }

    #[test]
    fn flags_are_validated_before_any_input_is_touched() {
        let options = parse(&["-fi", "a", "b"]).expect("parses");
        assert_eq!(
            prepare_error(&options),
            "error: invalid regex flags `i`: this build of sd runs `c`, `e`, `m` and `s` only, and byte 0 is not one of them\n"
        );
    }

    #[test]
    fn fixed_mode_keeps_literal_semantics() {
        let options = parse(&["-F", "a", "$1"]).expect("parses");
        let prepared = prepare(&options).expect("accepted");
        let mut out = Vec::new();
        prepared.replace_into(&mut out, b"a").expect("matches");
        assert_eq!(out, b"$1");
        assert_eq!(prepared.unit_cap(), None);
    }

    #[test]
    fn fixed_mode_refuses_flags_before_any_input_is_touched() {
        for alias in ["-F", "-s", "--fixed-strings", "--string-mode"] {
            let options = parse(&[alias, "-fc", "a", "b"]).expect("parses");
            assert_eq!(prepare_error(&options), FIXED_FLAGS_ERROR);
        }
        // The refusal names the combination, so it wins over the flag bytes.
        let options = parse(&["-F", "-fi", "a", "b"]).expect("parses");
        assert_eq!(prepare_error(&options), FIXED_FLAGS_ERROR);
        // An empty value is still a value that was parsed.
        let options = parse(&["-F", "-f", "", "a", "b"]).expect("parses");
        assert_eq!(prepare_error(&options), FIXED_FLAGS_ERROR);
        // A missing value and a repeat stay ordinary command line errors.
        assert_eq!(
            parse_error(&["-F", "-fc", "-f"]),
            "error: a value is required for '--flags <FLAGS>' but none was supplied\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            parse_error(&["-F", "-fc", "-fm", "a", "b"]),
            "error: the argument '--flags <FLAGS>' cannot be used multiple times\n\nUsage: sd [OPTIONS] <FIND> <REPLACE_WITH> [FILES]...\n\nFor more information, try '--help'.\n"
        );
    }

    #[test]
    fn a_line_at_the_unit_cap_is_read_and_one_over_is_refused() {
        let options = parse(&["a", "b"]).expect("parses");
        let prepared = prepare(&options).expect("accepted");
        let cap = prepared.unit_cap().expect("regex mode has a cap");

        let mut at_cap = vec![b'a'; cap];
        at_cap.push(b'\n');
        let mut reader = std::io::BufReader::new(&at_cap[..]);
        let mut buffer = Vec::new();
        assert!(matches!(
            super::read_line(&mut reader, &mut buffer, Some(cap)),
            Ok(super::Line::Read)
        ));
        assert_eq!(buffer.len(), cap + 1);

        let mut over = vec![b'a'; cap + 1];
        over.push(b'\n');
        let mut reader = std::io::BufReader::new(&over[..]);
        let mut buffer = Vec::new();
        assert!(matches!(
            super::read_line(&mut reader, &mut buffer, Some(cap)),
            Ok(super::Line::TooLong)
        ));
        assert!(buffer.len() <= cap, "the cap is checked before every append");
    }

    #[test]
    fn across_reads_stop_at_the_aggregate_cap() {
        let options = parse(&["a", "b"]).expect("parses");
        let prepared = prepare(&options).expect("accepted");
        let unit = vec![b'a'; super::regex::MAX_UNIT];
        let mut aggregate = 0usize;
        for _ in 0..8 {
            let mut reader = std::io::BufReader::new(&unit[..]);
            let data = super::read_unit(&mut reader, &prepared, &mut aggregate).expect("fits");
            assert_eq!(data.len(), unit.len());
        }
        assert_eq!(aggregate, super::regex::MAX_AGGREGATE);
        let mut reader = std::io::BufReader::new(&unit[..]);
        assert_eq!(
            super::read_unit(&mut reader, &prepared, &mut aggregate).expect_err("refused"),
            super::regex::AGGREGATE_LIMIT.as_bytes()
        );
    }

    #[test]
    fn regex_is_the_default_and_reads_templates() {
        let options = parse(&["(a)", "<$1>"]).expect("parses");
        let prepared = prepare(&options).expect("accepted");
        assert_eq!(prepared.unit_cap(), Some(super::regex::MAX_UNIT));
        let mut out = Vec::new();
        prepared.replace_into(&mut out, b"a").expect("matches");
        assert_eq!(out, b"<a>");
    }
}
