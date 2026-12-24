//! Argument parsing, help text and usage diagnostics for the qsv binary.
//!
//! Parsing is a hand-written walk over the arguments: every option is accepted at
//! most once, "--" ends option parsing, "-" names standard input, and an option
//! that takes a value refuses a following token that looks like another option, so
//! a negative operand is never swallowed as a value.
//!
//! A rejected command line is a `UsageFailure`: one diagnostic line, the usage
//! line of the active command and a hint. No runtime failure repeats the usage
//! text.

use std::fmt;
use std::path::PathBuf;

/// Version printed by -V and --version, independent of the package version.
pub const VERSION: &str = "qsv 30.0.0";

/// Usage line repeated after a failure of the program itself.
pub const TOP_USAGE: &str = "Usage: qsv <COMMAND> [OPTIONS] [ARGUMENTS]";

/// Usage line repeated after a count failure.
pub const COUNT_USAGE: &str = "Usage: qsv count [OPTIONS] [INPUT]";

/// Usage line repeated after a select failure.
pub const SELECT_USAGE: &str = "Usage: qsv select [OPTIONS] <SELECTION> [INPUT]";

/// Usage line repeated after a slice failure.
pub const SLICE_USAGE: &str = "Usage: qsv slice [OPTIONS] [INPUT]";

/// Help text of the program itself, whose first line repeats `VERSION`.
pub const TOP_HELP: &str = "\
qsv 30.0.0
A bounded CSV rewrite of qsv: select, slice and count.

Usage: qsv <COMMAND> [OPTIONS] [ARGUMENTS]

Commands:
  select  Keep the named columns of every record
  slice   Keep a range of the data records
  count   Count the data records

Options:
  -h, --help     Print this help
  -V, --version  Print the version

Every command reads a plain CSV file, or standard input when the input is omitted or `-`.
The delimiter is a comma unless --delimiter says otherwise, or the input is named .tsv or .ssv.
Exit status is 0 for success, 1 for a failure and 2 for a misuse.
";

/// Help text of the count command.
pub const COUNT_HELP: &str = "\
qsv count: count the data records.

Usage: qsv count [OPTIONS] [INPUT]

Arguments:
  [INPUT]  A CSV file, or standard input when omitted or `-`

Options:
  -n, --no-headers       Count the first record too, since no record is the header
  -f, --flexible         Do not check that every record holds the first record's field count
  -d, --delimiter <ARG>  The field delimiter: one byte, `tab`, or `\\t`
  -h, --help             Print this help
";

/// Help text of the select command.
pub const SELECT_HELP: &str = "\
qsv select: keep the named columns of every record.

Usage: qsv select [OPTIONS] <SELECTION> [INPUT]

Arguments:
  <SELECTION>  A comma-separated list of positions, names and ranges, optionally led by !
  [INPUT]      A CSV file, or standard input when omitted or `-`

Options:
  -n, --no-headers       Read the first record as data rather than as the header
  -d, --delimiter <ARG>  The field delimiter: one byte, `tab`, or `\\t`
  -h, --help             Print this help
";

/// Help text of the slice command.
pub const SLICE_HELP: &str = "\
qsv slice: keep a range of the data records.

Usage: qsv slice [OPTIONS] [INPUT]

Arguments:
  [INPUT]  A CSV file, or standard input when omitted or `-`

Options:
  -s, --start <N>        The first data record to keep, zero-based (default 0)
  -e, --end <N>          The data record to stop before (default the end of the input)
  -l, --len <N>          How many data records to keep
  -i, --index <N>        Keep one data record; no other range option may be given
      --invert           Keep the records the range does not name
  -n, --no-headers       Read the first record as data rather than as the header
  -d, --delimiter <ARG>  The field delimiter: one byte, `tab`, or `\\t`
  -h, --help             Print this help
";

/// The largest slice operand the contract accepts, exclusive.
const MAX_OPERAND: u64 = 1 << 63;

/// A rejected command line: a diagnostic, a usage line and a help hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageFailure {
    detail: String,
    usage: &'static str,
}

impl UsageFailure {
    fn new(detail: impl Into<String>, usage: &'static str) -> Self {
        Self {
            detail: detail.into(),
            usage,
        }
    }
}

impl fmt::Display for UsageFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "error: {}\n\n{}\n\nFor more information, try '--help'.\n",
            self.detail, self.usage
        )
    }
}

/// Builds the usage failure for a SELECTION this rewrite cannot read.
pub fn selection_failure(selection: &str, reason: &str) -> UsageFailure {
    UsageFailure::new(
        format!("invalid value '{selection}' for '<SELECTION>': {reason}"),
        SELECT_USAGE,
    )
}

/// A parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Count(CountOptions),
    Select(SelectOptions),
    Slice(SliceOptions),
    /// Print this help text, then exit.
    Help(&'static str),
    Version,
}

/// Options for the count command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CountOptions {
    /// When set, every record is data and none is consumed as a header.
    pub no_headers: bool,
    /// When set, records may differ in width.
    pub flexible: bool,
    /// Input field delimiter override.
    pub delimiter: Option<u8>,
    /// File to read, or standard input when absent.
    pub input: Option<PathBuf>,
}

/// Options for the select command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectOptions {
    /// When set, every record is data and none is consumed as a header.
    pub no_headers: bool,
    /// Input field delimiter override.
    pub delimiter: Option<u8>,
    /// File to read, or standard input when absent.
    pub input: Option<PathBuf>,
    /// The selection list as it was written.
    pub selection: String,
}

/// Options for the slice command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SliceOptions {
    /// When set, every record is data and none is consumed as a header.
    pub no_headers: bool,
    /// Input field delimiter override.
    pub delimiter: Option<u8>,
    /// File to read, or standard input when absent.
    pub input: Option<PathBuf>,
    /// First data record to keep.
    pub start: Option<u64>,
    /// One past the last data record to keep.
    pub end: Option<u64>,
    /// Number of data records to keep.
    pub len: Option<u64>,
    /// The single data record to keep.
    pub index: Option<u64>,
    /// When set, the records the range leaves out are kept instead.
    pub invert: bool,
}

/// An option the parser recognizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flag {
    NoHeaders,
    Flexible,
    Delimiter,
    Start,
    End,
    Len,
    Index,
    Invert,
    Help,
}

impl Flag {
    /// The canonical long spelling, used in diagnostics.
    fn long(self) -> &'static str {
        match self {
            Flag::NoHeaders => "--no-headers",
            Flag::Flexible => "--flexible",
            Flag::Delimiter => "--delimiter",
            Flag::Start => "--start",
            Flag::End => "--end",
            Flag::Len => "--len",
            Flag::Index => "--index",
            Flag::Invert => "--invert",
            Flag::Help => "--help",
        }
    }

    fn from_long(name: &str) -> Option<Self> {
        Some(match name {
            "no-headers" => Flag::NoHeaders,
            "flexible" => Flag::Flexible,
            "delimiter" => Flag::Delimiter,
            "start" => Flag::Start,
            "end" => Flag::End,
            "len" => Flag::Len,
            "index" => Flag::Index,
            "invert" => Flag::Invert,
            "help" => Flag::Help,
            _ => return None,
        })
    }

    fn from_short(name: char) -> Option<Self> {
        Some(match name {
            'n' => Flag::NoHeaders,
            'f' => Flag::Flexible,
            'd' => Flag::Delimiter,
            's' => Flag::Start,
            'e' => Flag::End,
            'l' => Flag::Len,
            'i' => Flag::Index,
            'h' => Flag::Help,
            _ => return None,
        })
    }

    /// Whether the option carries a value.
    fn takes_value(self) -> bool {
        matches!(
            self,
            Flag::Delimiter | Flag::Start | Flag::End | Flag::Len | Flag::Index
        )
    }
}

/// The options one command offers, with its usage line and help text.
#[derive(Debug, Clone, Copy)]
struct Spec {
    usage: &'static str,
    help: &'static str,
    flags: &'static [Flag],
}

const COUNT_SPEC: Spec = Spec {
    usage: COUNT_USAGE,
    help: COUNT_HELP,
    flags: &[Flag::NoHeaders, Flag::Flexible, Flag::Delimiter, Flag::Help],
};

const SELECT_SPEC: Spec = Spec {
    usage: SELECT_USAGE,
    help: SELECT_HELP,
    flags: &[Flag::NoHeaders, Flag::Delimiter, Flag::Help],
};

const SLICE_SPEC: Spec = Spec {
    usage: SLICE_USAGE,
    help: SLICE_HELP,
    flags: &[
        Flag::NoHeaders,
        Flag::Delimiter,
        Flag::Start,
        Flag::End,
        Flag::Len,
        Flag::Index,
        Flag::Invert,
        Flag::Help,
    ],
};

impl Spec {
    fn offers(self, flag: Flag) -> bool {
        self.flags.contains(&flag)
    }
}

/// Options collected while the arguments are walked.
#[derive(Default)]
struct Options {
    no_headers: bool,
    flexible: bool,
    delimiter: Option<u8>,
    start: Option<u64>,
    end: Option<u64>,
    len: Option<u64>,
    index: Option<u64>,
    invert: bool,
    positionals: Vec<String>,
}

/// What a walk over the arguments produced.
enum Outcome {
    Help,
    Options(Options),
}

/// Parses the arguments that follow the program name.
pub fn parse(args: &[String]) -> Result<Command, UsageFailure> {
    let command = match args.first() {
        Some(command) => command.as_str(),
        None => return Err(UsageFailure::new("a command is required", TOP_USAGE)),
    };
    let rest = &args[1..];
    match command {
        "-h" | "--help" => Ok(Command::Help(TOP_HELP)),
        "-V" | "--version" => Ok(Command::Version),
        "count" => parse_count(rest),
        "select" => parse_select(rest),
        "slice" => parse_slice(rest),
        other if other.starts_with('-') && other.len() > 1 => Err(UsageFailure::new(
            format!("unexpected argument '{other}' found"),
            TOP_USAGE,
        )),
        other => Err(UsageFailure::new(
            format!("unexpected argument '{other}' found; the commands are select, slice and count"),
            TOP_USAGE,
        )),
    }
}

fn parse_count(tokens: &[String]) -> Result<Command, UsageFailure> {
    let options = match walk(tokens, COUNT_SPEC)? {
        Outcome::Help => return Ok(Command::Help(COUNT_SPEC.help)),
        Outcome::Options(options) => options,
    };
    Ok(Command::Count(CountOptions {
        no_headers: options.no_headers,
        flexible: options.flexible,
        delimiter: options.delimiter,
        input: single_input(&options.positionals, COUNT_SPEC)?,
    }))
}

fn parse_select(tokens: &[String]) -> Result<Command, UsageFailure> {
    let options = match walk(tokens, SELECT_SPEC)? {
        Outcome::Help => return Ok(Command::Help(SELECT_SPEC.help)),
        Outcome::Options(options) => options,
    };
    let (selection, rest) = match options.positionals.split_first() {
        Some((selection, rest)) => (selection.clone(), rest),
        None => {
            return Err(UsageFailure::new(
                "the following required arguments were not provided:\n  <SELECTION>",
                SELECT_USAGE,
            ))
        }
    };
    Ok(Command::Select(SelectOptions {
        no_headers: options.no_headers,
        delimiter: options.delimiter,
        input: single_input(rest, SELECT_SPEC)?,
        selection,
    }))
}

fn parse_slice(tokens: &[String]) -> Result<Command, UsageFailure> {
    let options = match walk(tokens, SLICE_SPEC)? {
        Outcome::Help => return Ok(Command::Help(SLICE_SPEC.help)),
        Outcome::Options(options) => options,
    };
    Ok(Command::Slice(SliceOptions {
        no_headers: options.no_headers,
        delimiter: options.delimiter,
        input: single_input(&options.positionals, SLICE_SPEC)?,
        start: options.start,
        end: options.end,
        len: options.len,
        index: options.index,
        invert: options.invert,
    }))
}

/// Walks the arguments of one command, rejecting anything it does not offer.
fn walk(tokens: &[String], spec: Spec) -> Result<Outcome, UsageFailure> {
    let mut options = Options::default();
    let mut seen: Vec<Flag> = Vec::new();
    let mut positional_only = false;
    let mut next = 0;
    while next < tokens.len() {
        let token = tokens[next].as_str();
        next += 1;
        if positional_only || token == "-" || !token.starts_with('-') {
            options.positionals.push(token.to_owned());
            continue;
        }
        if token == "--" {
            positional_only = true;
            continue;
        }
        let (flag, inline) = split_option(token, spec)?;
        if flag == Flag::Help {
            return Ok(Outcome::Help);
        }
        if seen.contains(&flag) {
            return Err(UsageFailure::new(
                format!(
                    "the argument '{}' cannot be used multiple times",
                    flag.long()
                ),
                spec.usage,
            ));
        }
        seen.push(flag);
        let value = if flag.takes_value() {
            match inline {
                Some(value) if !value.is_empty() => value,
                Some(_) => return Err(missing_value(flag, spec)),
                None => match tokens.get(next) {
                    Some(value) if !looks_like_option(value) => {
                        next += 1;
                        value.as_str()
                    }
                    _ => return Err(missing_value(flag, spec)),
                },
            }
        } else {
            if let Some(value) = inline {
                return Err(UsageFailure::new(
                    format!(
                        "unexpected value '{value}' for '{}' found; no more were expected",
                        flag.long()
                    ),
                    spec.usage,
                ));
            }
            ""
        };
        options.set(flag, value, spec)?;
    }
    Ok(Outcome::Options(options))
}

/// Whether a token would be read as an option rather than as a value.
fn looks_like_option(token: &str) -> bool {
    token.len() > 1 && token.starts_with('-')
}

/// The diagnostic for an option whose value is missing.
fn missing_value(flag: Flag, spec: Spec) -> UsageFailure {
    UsageFailure::new(
        format!(
            "a value is required for '{}' but none was supplied",
            flag.long()
        ),
        spec.usage,
    )
}

/// Splits one option token into its flag and its inline value, if any.
fn split_option(token: &str, spec: Spec) -> Result<(Flag, Option<&str>), UsageFailure> {
    if let Some(body) = token.strip_prefix("--") {
        let (name, inline) = match body.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (body, None),
        };
        let flag = Flag::from_long(name)
            .filter(|flag| spec.offers(*flag))
            .ok_or_else(|| {
                UsageFailure::new(format!("unexpected argument '--{name}' found"), spec.usage)
            })?;
        return Ok((flag, inline));
    }
    let mut chars = token[1..].chars();
    let name = chars.next().unwrap_or_default();
    let flag = Flag::from_short(name)
        .filter(|flag| spec.offers(*flag))
        .ok_or_else(|| {
            UsageFailure::new(format!("unexpected argument '{token}' found"), spec.usage)
        })?;
    let rest = chars.as_str();
    Ok((flag, if rest.is_empty() { None } else { Some(rest) }))
}

impl Options {
    fn set(&mut self, flag: Flag, value: &str, spec: Spec) -> Result<(), UsageFailure> {
        match flag {
            Flag::NoHeaders => self.no_headers = true,
            Flag::Flexible => self.flexible = true,
            Flag::Delimiter => self.delimiter = Some(parse_delimiter(value, spec)?),
            Flag::Start => self.start = Some(parse_operand(flag, value, spec)?),
            Flag::End => self.end = Some(parse_operand(flag, value, spec)?),
            Flag::Len => self.len = Some(parse_operand(flag, value, spec)?),
            Flag::Index => self.index = Some(parse_operand(flag, value, spec)?),
            Flag::Invert => self.invert = true,
            Flag::Help => {}
        }
        Ok(())
    }
}

/// Reads the single optional input path of a command.
fn single_input(positionals: &[String], spec: Spec) -> Result<Option<PathBuf>, UsageFailure> {
    match positionals {
        [] => Ok(None),
        [input] => Ok(Some(PathBuf::from(input))),
        [_, extra, ..] => Err(UsageFailure::new(
            format!("unexpected argument '{extra}' found; too many arguments"),
            spec.usage,
        )),
    }
}

/// Reads a slice operand: a nonnegative integer below 2^63.
///
/// An operand this large is a usage failure, so it is rejected before the input is
/// opened. Bounds computed from valid operands keep their own checked semantics at
/// run time.
fn parse_operand(flag: Flag, value: &str, spec: Spec) -> Result<u64, UsageFailure> {
    let invalid = |reason: &str| {
        UsageFailure::new(
            format!("invalid value '{value}' for '{}': {reason}", flag.long()),
            spec.usage,
        )
    };
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid("expected a non-negative integer"));
    }
    let too_large = format!("expected a non-negative integer below {MAX_OPERAND}");
    let operand: u64 = value.parse().map_err(|_| invalid(&too_large))?;
    if operand >= MAX_OPERAND {
        return Err(invalid(&too_large));
    }
    Ok(operand)
}

/// Reads a delimiter: one allowed byte, the word tab, the two characters \t, or a
/// literal tab.
fn parse_delimiter(value: &str, spec: Spec) -> Result<u8, UsageFailure> {
    let invalid = |reason: &str| {
        UsageFailure::new(
            format!("invalid value '{value}' for '--delimiter': {reason}"),
            spec.usage,
        )
    };
    if value == "tab" || value == "\t" || value == "\\t" {
        return Ok(b'\t');
    }
    match value.as_bytes() {
        [byte] => match *byte {
            b'"' | b'\r' | b'\n' => {
                Err(invalid("the quote and the line ends are the reader's own syntax"))
            }
            other => Ok(other),
        },
        _ => Err(invalid("expected one byte, 'tab' or '\\t'")),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        parse, selection_failure, Command, CountOptions, SelectOptions, SliceOptions, COUNT_HELP,
        COUNT_USAGE, SELECT_HELP, SELECT_USAGE, SLICE_HELP, SLICE_USAGE, TOP_HELP, TOP_USAGE,
    };
    use std::path::PathBuf;

    /// Each slice operand, as its short and canonical long spelling.
    const OPERANDS: [(&str, &str); 4] = [
        ("-s", "--start"),
        ("-e", "--end"),
        ("-l", "--len"),
        ("-i", "--index"),
    ];

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    fn count_options(items: &[&str]) -> CountOptions {
        match parse(&args(items)) {
            Ok(Command::Count(options)) => options,
            other => panic!("expected count options, got {other:?}"),
        }
    }

    fn select_options(items: &[&str]) -> SelectOptions {
        match parse(&args(items)) {
            Ok(Command::Select(options)) => options,
            other => panic!("expected select options, got {other:?}"),
        }
    }

    fn slice_options(items: &[&str]) -> SliceOptions {
        match parse(&args(items)) {
            Ok(Command::Slice(options)) => options,
            other => panic!("expected slice options, got {other:?}"),
        }
    }

    fn failure(items: &[&str]) -> super::UsageFailure {
        match parse(&args(items)) {
            Err(failure) => failure,
            other => panic!("expected a usage failure, got {other:?}"),
        }
    }

    fn detail(items: &[&str]) -> String {
        failure(items).detail
    }

    #[test]
    fn parses_plain_commands() {
        assert_eq!(
            parse(&args(&["count"])),
            Ok(Command::Count(CountOptions::default()))
        );
        assert_eq!(
            parse(&args(&["slice"])),
            Ok(Command::Slice(SliceOptions::default()))
        );
    }

    #[test]
    fn parses_count_flags() {
        let options = count_options(&["count", "-n", "--flexible"]);
        assert!(options.no_headers);
        assert!(options.flexible);
        assert_eq!(options.delimiter, None);
        assert_eq!(options.input, None);
    }

    #[test]
    fn parses_every_delimiter_spelling() {
        for spelling in ["tab", "\t", "\\t"] {
            assert_eq!(
                count_options(&["count", "-d", spelling]).delimiter,
                Some(b'\t'),
                "spelling {spelling:?}"
            );
        }
        assert_eq!(
            count_options(&["count", "--delimiter=;"]).delimiter,
            Some(b';')
        );
        assert_eq!(count_options(&["count", "-d", "|"]).delimiter, Some(b'|'));
        assert_eq!(count_options(&["count", "-d", "t"]).delimiter, Some(b't'));
    }

    #[test]
    fn rejects_a_delimiter_it_cannot_read() {
        for value in ["ab", "TAB", "Tabs"] {
            assert_eq!(
                detail(&["count", "--delimiter", value]),
                format!(
                    "invalid value '{value}' for '--delimiter': expected one byte, 'tab' or '\\t'"
                )
            );
        }
        for missing in [&["count", "-d"][..], &["count", "--delimiter="][..]] {
            assert_eq!(
                detail(missing),
                "a value is required for '--delimiter' but none was supplied"
            );
        }
        for own in ["\"", "\r", "\n"] {
            assert_eq!(
                detail(&["count", "-d", own]),
                format!(
                    "invalid value '{own}' for '--delimiter': the quote and the line ends are the reader's own syntax"
                )
            );
        }
    }

    #[test]
    fn parses_an_input_path() {
        assert_eq!(
            count_options(&["count", "data.tsv"]).input,
            Some(PathBuf::from("data.tsv"))
        );
        assert_eq!(
            count_options(&["count", "-n", "data.csv"]).input,
            Some(PathBuf::from("data.csv"))
        );
        assert_eq!(
            detail(&["count", "a.csv", "b.csv"]),
            "unexpected argument 'b.csv' found; too many arguments"
        );
    }

    #[test]
    fn prints_the_documented_help_and_version() {
        assert_eq!(parse(&args(&["-h"])), Ok(Command::Help(TOP_HELP)));
        assert_eq!(parse(&args(&["--help"])), Ok(Command::Help(TOP_HELP)));
        assert_eq!(parse(&args(&["count", "-h"])), Ok(Command::Help(COUNT_HELP)));
        assert_eq!(
            parse(&args(&["count", "--help"])),
            Ok(Command::Help(COUNT_HELP))
        );
        assert_eq!(
            parse(&args(&["select", "-h"])),
            Ok(Command::Help(SELECT_HELP))
        );
        assert_eq!(
            parse(&args(&["slice", "--help"])),
            Ok(Command::Help(SLICE_HELP))
        );
        assert_eq!(parse(&args(&["-V"])), Ok(Command::Version));
        assert_eq!(parse(&args(&["--version"])), Ok(Command::Version));
    }

    #[test]
    fn help_texts_carry_their_usage_line() {
        assert!(TOP_HELP.starts_with("qsv 30.0.0\n"));
        assert!(COUNT_HELP.starts_with("qsv count: "));
        assert!(SELECT_HELP.starts_with("qsv select: "));
        assert!(SLICE_HELP.starts_with("qsv slice: "));
        for (text, usage) in [
            (TOP_HELP, TOP_USAGE),
            (COUNT_HELP, COUNT_USAGE),
            (SELECT_HELP, SELECT_USAGE),
            (SLICE_HELP, SLICE_USAGE),
        ] {
            assert!(text.contains(usage), "help text misses {usage}");
            assert!(text.ends_with('\n'));
            assert!(!text.ends_with("\n\n"));
        }
    }

    #[test]
    fn only_three_commands_exist() {
        for name in ["help", "version", "rows", "COUNT"] {
            assert_eq!(
                detail(&[name]),
                format!(
                    "unexpected argument '{name}' found; the commands are select, slice and count"
                )
            );
        }
        assert_eq!(detail(&["count", "-V"]), "unexpected argument '-V' found");
        assert_eq!(
            detail(&["select", "1", "--version"]),
            "unexpected argument '--version' found"
        );
    }

    #[test]
    fn rejects_a_missing_or_unknown_command() {
        assert_eq!(detail(&[]), "a command is required");
        assert_eq!(failure(&[]).usage, TOP_USAGE);
        assert_eq!(detail(&["-x"]), "unexpected argument '-x' found");
    }

    #[test]
    fn rejects_unknown_options() {
        assert_eq!(
            detail(&["count", "--width"]),
            "unexpected argument '--width' found"
        );
        assert_eq!(
            detail(&["count", "--width=3"]),
            "unexpected argument '--width' found"
        );
        assert_eq!(detail(&["count", "-t"]), "unexpected argument '-t' found");
        assert_eq!(failure(&["count", "--width"]).usage, COUNT_USAGE);
        assert_eq!(
            detail(&["select", "1", "--flexible"]),
            "unexpected argument '--flexible' found"
        );
        assert_eq!(
            detail(&["count", "--invert"]),
            "unexpected argument '--invert' found"
        );
        assert_eq!(detail(&["slice", "-t"]), "unexpected argument '-t' found");
    }

    #[test]
    fn rejects_repeated_options() {
        assert_eq!(
            detail(&["count", "-n", "--no-headers"]),
            "the argument '--no-headers' cannot be used multiple times"
        );
        assert_eq!(
            detail(&["count", "-d", ";", "-d", ","]),
            "the argument '--delimiter' cannot be used multiple times"
        );
        assert_eq!(
            detail(&["slice", "-s", "1", "--start", "2"]),
            "the argument '--start' cannot be used multiple times"
        );
        assert_eq!(
            detail(&["slice", "--invert", "--invert"]),
            "the argument '--invert' cannot be used multiple times"
        );
    }

    #[test]
    fn rejects_missing_and_unexpected_values() {
        assert_eq!(
            detail(&["slice", "-s"]),
            "a value is required for '--start' but none was supplied"
        );
        assert_eq!(
            detail(&["slice", "-s", "-1"]),
            "a value is required for '--start' but none was supplied"
        );
        assert_eq!(
            detail(&["slice", "--start="]),
            "a value is required for '--start' but none was supplied"
        );
        assert_eq!(
            detail(&["slice", "--invert=1"]),
            "unexpected value '1' for '--invert' found; no more were expected"
        );
        assert_eq!(
            detail(&["count", "-n1"]),
            "unexpected value '1' for '--no-headers' found; no more were expected"
        );
    }

    #[test]
    fn parses_select_selections() {
        assert_eq!(select_options(&["select", "1,3"]).selection, "1,3");
        assert_eq!(select_options(&["select", "!2-4"]).selection, "!2-4");
        let options = select_options(&["select", "-n", "name", "data.csv"]);
        assert!(options.no_headers);
        assert_eq!(options.selection, "name");
        assert_eq!(options.input, Some(PathBuf::from("data.csv")));
    }

    #[test]
    fn requires_a_selection() {
        assert_eq!(
            detail(&["select"]),
            "the following required arguments were not provided:\n  <SELECTION>"
        );
        assert_eq!(failure(&["select"]).usage, SELECT_USAGE);
        assert_eq!(
            detail(&["select", "1", "a.csv", "b.csv"]),
            "unexpected argument 'b.csv' found; too many arguments"
        );
    }

    #[test]
    fn keeps_a_positional_after_the_option_terminator() {
        assert_eq!(select_options(&["select", "--", "-1"]).selection, "-1");
        assert_eq!(
            select_options(&["select", "--", "-1", "-"]).input,
            Some(PathBuf::from("-"))
        );
        assert_eq!(
            slice_options(&["slice", "--", "-"]).input,
            Some(PathBuf::from("-"))
        );
        assert_eq!(count_options(&["count", "-"]).input, Some(PathBuf::from("-")));
    }

    #[test]
    fn parses_slice_bounds() {
        let options = slice_options(&["slice", "-s", "1", "--end", "3", "--invert"]);
        assert_eq!(options.start, Some(1));
        assert_eq!(options.end, Some(3));
        assert_eq!(options.len, None);
        assert_eq!(options.index, None);
        assert!(options.invert);

        let options = slice_options(&["slice", "--start=0", "-l2"]);
        assert_eq!(options.start, Some(0));
        assert_eq!(options.len, Some(2));

        let options = slice_options(&["slice", "-i4", "data.csv"]);
        assert_eq!(options.index, Some(4));
        assert_eq!(options.input, Some(PathBuf::from("data.csv")));
    }

    #[test]
    fn accepts_each_operand_at_its_upper_boundary() {
        let bound = Some(9_223_372_036_854_775_807);
        for (short, _) in OPERANDS {
            let options = slice_options(&["slice", short, "9223372036854775807"]);
            match short {
                "-s" => assert_eq!(options.start, bound),
                "-e" => assert_eq!(options.end, bound),
                "-l" => assert_eq!(options.len, bound),
                _ => assert_eq!(options.index, bound),
            }
        }
    }

    #[test]
    fn rejects_oversized_and_unreadable_operands() {
        for (short, long) in OPERANDS {
            for oversized in ["9223372036854775808", "99999999999999999999999999"] {
                let expected = format!(
                    "invalid value '{oversized}' for '{long}': expected a non-negative integer below 9223372036854775808"
                );
                assert_eq!(detail(&["slice", short, oversized]), expected);
                let inline = format!("{long}={oversized}");
                assert_eq!(detail(&["slice", inline.as_str()]), expected);
            }
            for unreadable in ["one", "1.5", "", "1 2"] {
                let expected = format!(
                    "invalid value '{unreadable}' for '{long}': expected a non-negative integer"
                );
                assert_eq!(detail(&["slice", short, unreadable]), expected);
            }
            for unreadable in ["one", "1.5", "1 2"] {
                let expected = format!(
                    "invalid value '{unreadable}' for '{long}': expected a non-negative integer"
                );
                let inline = format!("{long}={unreadable}");
                assert_eq!(detail(&["slice", inline.as_str()]), expected);
            }
            // An empty inline value is a missing value, not an unreadable one.
            let empty = format!("{long}=");
            assert_eq!(
                detail(&["slice", empty.as_str()]),
                format!("a value is required for '{long}' but none was supplied")
            );
            // A negative operand after the option is an unbound option, so the
            // value is missing rather than invalid.
            assert_eq!(
                detail(&["slice", short, "-1"]),
                format!("a value is required for '{long}' but none was supplied")
            );
        }
    }

    #[test]
    fn renders_the_documented_usage_failures() {
        assert_eq!(
            failure(&[]).to_string(),
            "error: a command is required\n\nUsage: qsv <COMMAND> [OPTIONS] [ARGUMENTS]\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            failure(&["select"]).to_string(),
            "error: the following required arguments were not provided:\n  <SELECTION>\n\nUsage: qsv select [OPTIONS] <SELECTION> [INPUT]\n\nFor more information, try '--help'.\n"
        );
    }

    #[test]
    fn builds_the_selection_usage_failure() {
        assert_eq!(
            selection_failure("1-2-3", "unsupported selector").to_string(),
            "error: invalid value '1-2-3' for '<SELECTION>': unsupported selector\n\nUsage: qsv select [OPTIONS] <SELECTION> [INPUT]\n\nFor more information, try '--help'.\n"
        );
    }
}
