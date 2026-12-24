//! Command-line interface: arguments in, one result out.
//!
//! The interface is the historical one, minus everything that would need state:
//!
//! - positionals are joined with single spaces and form one expression, which is
//!   flushed into the batch list before every `-e`/`--eval` and `-f`/`--file`, so
//!   the encounter order of mixed arguments is preserved;
//! - `--` ends option parsing, and every remaining argument is expression text,
//!   so a negative operand such as `-1` can follow it without being read as a
//!   flag;
//! - `-e`/`--eval` takes the next argument as one expression and `-f`/`--file`
//!   takes the next argument as a path, each reporting `expected an expression`
//!   or `expected a filename` when it is missing;
//! - `help`, `-h`, `--help` print the help text and `-v`, `-V`, `--version` print
//!   [`VERSION`], in ordinary option position, even when more arguments follow.
//!   Help wins over version whatever their order, so `--version --help` prints the
//!   help text, and neither is an option once `--` has ended option parsing or
//!   where it is the value of `-e`/`-f`;
//! - with no batches at all the whole of stdin is the source, and an empty
//!   readable stdin is a success that prints nothing. A source is read up to the
//!   grammar's 16 KiB cap and no further, so an over-long stream is rejected while
//!   its writer is still open, and a positional group is accumulated under the
//!   same bound.
//!
//! An argument that is already past that cap -- an `-e` value or the joined
//! positional group -- is not a failure of the interface: it becomes a
//! [`Batch::ExpressionTooLong`] marker and is refused where that batch would have
//! run, so an earlier batch's failure is still the one reported and an over-long
//! argument keeps its own slot in the run.
//!
//! Anything else that starts with `-` is expression text: only the switches
//! above are reserved, so `-1+2` and `--nonsense` reach the parser and fail there.
//!
//! Batches are stateless and sequential: each is evaluated on its own, a failure
//! stops the run, and only the final result reaches stdout. A run succeeds with
//! exit code 0, prints the final result followed by one LF, and prints nothing at
//! all when that result is empty; a failure exits 1, leaves stdout empty and
//! writes `Error: ` and the diagnostic to stderr.
//!
//! Diagnostics are the reference wording, translated here from the core's typed
//! failures so that no span or internal detail leaks out:
//!
//! | failure | text |
//! | --- | --- |
//! | empty expression | nothing, a successful empty result |
//! | input, token or nesting limit | `expression too long`, `expression too complex`, `expression nested too deeply` |
//! | syntax, unmatched parenthesis, number syntax, out-of-limit target power | `unexpected input found` |
//! | unknown name | `unknown identifier 'NAME'` |
//! | exact arithmetic | `division by zero`, `zero to the power of zero is undefined`, `number out of range`, `exponent out of range` |
//! | non-whole exponent | `non-integer exponent` |
//! | exponent written with a unit | `exponent has a unit` |
//! | unit exponent past its cap while composing | `unit exponent out of range` |
//! | incompatible conversion, addition or subtraction | `cannot convert from m to s: units 'meter' and 'second' are incompatible` |
//!
//! The last one names the operand that would have to change first: for a
//! conversion that is the expression being converted, and for `+`/`-` it is the
//! right operand, because the left operand's unit is what both would have to
//! agree on. The pair before the colon is each side's display unit as it was
//! written, so a conversion target names the factors it asked for -- in order,
//! with their repeats, their aliases and their zero-power factors, `1 s to m*m`
//! naming `m m` and `1 m to h/h` naming `h / h` -- while an operand of `+`/`-`
//! names its canonical unit. One unit is named differently here: an alias of the
//! minute is plural, but only as the last factor of the numerator and only where
//! that factor is written without an exponent, so `1 min + 1 kg`, `1 kg to min`
//! and `1 kg to minute` report `cannot convert from kg to mins` and `... to
//! minutes`, while `1 kg to min*h` still names `min h`, `1 kg to h*min` names
//! `h mins`, `1 kg to min/min` names `mins / min` and `1 kg to min^2` names
//! `min^2`. A successful `1 min` still renders as `min` and every other unit
//! keeps the spelling its display uses, `hrs` and `cm` included. The pair
//! after it is the base dimension those units expand to, in meter, kilogram and
//! second, which is `unitless` when the dimensions cancel.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;

use crate::grammar::{eval_display_detailed, EvalFailure, GrammarError, MAX_INPUT_BYTES};
use crate::quantity::Quantity;
use crate::rational::{ParseError, RationalError};
use crate::unit::UnitId;

/// The version this interface reports.
///
/// It is the reference calculator's version, which is what the help text and
/// `--version` are for; the Cargo package version is the rewrite's own and does
/// not reach the user.
pub const VERSION: &str = "1.5.9";

/// Where the manual lives, as printed by the help text.
pub const MANUAL_URL: &str = "https://printfn.github.io/fend/documentation/";

/// The directories the help text reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    /// Directory that would hold `config.toml`.
    pub config: PathBuf,
    /// Directory that would hold `history`.
    pub state: PathBuf,
    /// Cache directory.
    pub cache: PathBuf,
}

impl Paths {
    /// The directories named by this process's environment.
    pub fn from_env() -> Paths {
        Paths::from_lookup(|name| std::env::var_os(name))
    }

    /// The directories named by `lookup`, for a caller that supplies its own
    /// environment.
    ///
    /// `FEND_CONFIG_DIR`, `FEND_STATE_DIR` and `FEND_CACHE_DIR` win when they
    /// are set and non-empty. Otherwise the XDG layout is used, which is what
    /// the reference reports on this platform: `$XDG_CONFIG_HOME/fend`,
    /// `$XDG_STATE_HOME/fend` and `$XDG_CACHE_HOME/fend`, falling back to
    /// `$HOME/.config/fend`, `$HOME/.local/state/fend` and `$HOME/.cache/fend`,
    /// and finally to the relative `fend` when no home is known. Nothing reads
    /// or writes those directories: this stage has no configuration or history.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Paths {
        Paths {
            config: directory(&lookup, "FEND_CONFIG_DIR", "XDG_CONFIG_HOME", ".config"),
            state: directory(&lookup, "FEND_STATE_DIR", "XDG_STATE_HOME", ".local/state"),
            cache: directory(&lookup, "FEND_CACHE_DIR", "XDG_CACHE_HOME", ".cache"),
        }
    }
}

/// One directory: the dedicated setting, then the XDG one, then `$HOME`.
fn directory(
    lookup: &impl Fn(&str) -> Option<OsString>,
    setting: &str,
    xdg: &str,
    home_suffix: &str,
) -> PathBuf {
    if let Some(value) = set(lookup(setting)) {
        return PathBuf::from(value);
    }
    if let Some(value) = set(lookup(xdg)) {
        return PathBuf::from(value).join("fend");
    }
    if let Some(home) = set(lookup("HOME")) {
        return PathBuf::from(home).join(home_suffix).join("fend");
    }
    PathBuf::from("fend")
}

/// A setting counts only when it is present and not empty.
fn set(value: Option<OsString>) -> Option<OsString> {
    value.filter(|value| !value.is_empty())
}

/// The help text, ending with one LF.
pub fn help_text(paths: &Paths) -> String {
    format!(
        "For more information on how to use fend, please take a look at the manual:\n\
         {MANUAL_URL}\n\
         \n\
         Version: {VERSION}\n\
         Config file: {}\n\
         History file: {}\n\
         Cache directory: {}\n",
        paths.config.join("config.toml").display(),
        paths.state.join("history").display(),
        paths.cache.display(),
    )
}

/// The version text, ending with one LF.
pub fn version_text() -> String {
    format!("{VERSION}\n")
}

/// One unit of work: an expression, or a file whose whole contents are one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Batch {
    /// An expression given on the command line.
    Expression(String),
    /// An expression given on the command line that is already longer than the
    /// grammar's input cap, as an `-e`/`--eval` value or as the joined positional
    /// group. It is a marker rather than text, so nothing is copied, and it is
    /// refused at the batch's own slot in the run.
    ExpressionTooLong,
    /// A file read as one expression.
    File(PathBuf),
}

/// What the arguments ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Print the help text.
    Help,
    /// Print the version.
    Version,
    /// Evaluate the batches in order, or all of stdin when there are none.
    Evaluate(Vec<Batch>),
}

/// A failure of the interface itself, before any expression runs.
#[derive(Debug)]
pub enum CliError {
    /// An argument is not valid UTF-8.
    ///
    /// Arguments arrive as OS strings, so this is diagnosed instead of
    /// panicking; it is distinct from a malformed input stream.
    InvalidArgumentUtf8,
    /// `-e`/`--eval` had no value.
    ExpectedExpression,
    /// `-f`/`--file` had no value.
    ExpectedFilename,
    /// A source that is read here -- the standard input or a file -- is longer
    /// than the grammar's input cap.
    ///
    /// An over-long argument is not diagnosed at this level: it becomes a
    /// [`Batch::ExpressionTooLong`] marker instead, so it fails at its own slot in
    /// the run rather than before the run starts.
    ExpressionTooLong,
    /// A source is not valid UTF-8: reported with the operating system's own
    /// wording for a malformed stream, which is what a whole-source read said
    /// before the read was bounded.
    MalformedInput,
    /// Reading a file or the standard input failed: the operating system's
    /// message, which carries its own error number.
    Io(io::Error),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::InvalidArgumentUtf8 => f.write_str("an argument is not valid UTF-8"),
            CliError::ExpectedExpression => f.write_str("expected an expression"),
            CliError::ExpectedFilename => f.write_str("expected a filename"),
            CliError::ExpressionTooLong => f.write_str("expression too long"),
            CliError::MalformedInput => f.write_str("stream did not contain valid UTF-8"),
            CliError::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for CliError {}

impl From<io::Error> for CliError {
    fn from(error: io::Error) -> Self {
        CliError::Io(error)
    }
}

/// Split the arguments into the action they ask for.
///
/// `args` excludes the program name. Splitting is stateless and order
/// preserving: see the module documentation for the rules.
pub fn parse_args(args: &[OsString]) -> Result<Action, CliError> {
    let mut batches: Vec<Batch> = Vec::new();
    let mut positional = Positional::default();
    let mut options_ended = false;
    let mut version_requested = false;
    let mut index = 0usize;
    while let Some(argument) = args.get(index) {
        let text = argument.to_str().ok_or(CliError::InvalidArgumentUtf8)?;
        if options_ended {
            positional.push(text);
            index += 1;
            continue;
        }
        match text {
            // Help answers at once and wins over version, so a version flag only
            // records its request and the scan goes on: `--version --help` still
            // prints the help text.
            "help" | "-h" | "--help" => return Ok(Action::Help),
            "-v" | "-V" | "--version" => version_requested = true,
            "-e" | "--eval" => {
                flush(&mut batches, &mut positional);
                let value = args.get(index + 1).ok_or(CliError::ExpectedExpression)?;
                let value = value.to_str().ok_or(CliError::InvalidArgumentUtf8)?;
                batches.push(expression_batch(value));
                index += 1;
            }
            "-f" | "--file" => {
                flush(&mut batches, &mut positional);
                let value = args.get(index + 1).ok_or(CliError::ExpectedFilename)?;
                let value = value.to_str().ok_or(CliError::InvalidArgumentUtf8)?;
                batches.push(Batch::File(PathBuf::from(value)));
                index += 1;
            }
            "--" => options_ended = true,
            _ => positional.push(text),
        }
        index += 1;
    }
    if version_requested {
        return Ok(Action::Version);
    }
    flush(&mut batches, &mut positional);
    Ok(Action::Evaluate(batches))
}

/// One `-e`/`--eval` value as a batch.
///
/// A value past the grammar's input cap can never be an expression, so it is kept
/// as a marker instead of being copied; the refusal belongs where the batch is
/// evaluated, which keeps its place in the run's order.
fn expression_batch(value: &str) -> Batch {
    if value.len() > MAX_INPUT_BYTES {
        Batch::ExpressionTooLong
    } else {
        Batch::Expression(String::from(value))
    }
}

/// The positional group so far: its arguments are one expression, joined by
/// single spaces.
///
/// The group is bounded by the grammar's input cap as it is accumulated, so a run
/// of positionals that could never be one expression is never built: exactly
/// [`MAX_INPUT_BYTES`] bytes are accepted, and the first part that would need one
/// more is not copied but marks the group, which keeps the rest of the scan
/// independent of the group's length. An empty argument is still an argument, so
/// it counts for the separator and contributes no bytes of its own.
#[derive(Default)]
struct Positional {
    /// The accepted bytes, joined by single spaces.
    text: String,
    /// How many arguments the group holds, empty ones included.
    parts: usize,
    /// Whether a part was refused for reaching past [`MAX_INPUT_BYTES`].
    too_long: bool,
}

impl Positional {
    /// Add one argument, copied only while the group stays within the cap.
    fn push(&mut self, part: &str) {
        let separator = usize::from(self.parts > 0);
        self.parts += 1;
        if self.too_long {
            return;
        }
        if self.text.len() + separator + part.len() > MAX_INPUT_BYTES {
            self.too_long = true;
            return;
        }
        if separator == 1 {
            self.text.push(' ');
        }
        self.text.push_str(part);
    }
}

/// End the positional group: its arguments are one expression, joined by single
/// spaces.
///
/// An empty group adds no batch, and a bound reached during accumulation is not a
/// failure of the interface: the group becomes a [`Batch::ExpressionTooLong`]
/// marker, which is refused where that batch would have run. So a failure from an
/// earlier batch still comes first, and `expression too long` keeps the group's own
/// slot in the run rather than the slot of the switch that ended it.
fn flush(batches: &mut Vec<Batch>, positional: &mut Positional) {
    let group = std::mem::take(positional);
    if group.parts == 0 {
        return;
    }
    if group.too_long {
        batches.push(Batch::ExpressionTooLong);
    } else {
        batches.push(Batch::Expression(group.text));
    }
}

/// Run the interface, returning the process exit code.
///
/// The streams are supplied by the caller so that the whole interface can be
/// exercised without a process; the binary passes the process's own.
pub fn run(
    args: &[OsString],
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    match execute(args, stdin) {
        Ok(text) => {
            if stdout.write_all(text.as_bytes()).is_err() || stdout.flush().is_err() {
                return 1;
            }
            0
        }
        Err(message) => {
            let _ = writeln!(stderr, "Error: {message}");
            let _ = stderr.flush();
            1
        }
    }
}

/// The exact stdout text of a successful run.
fn execute(args: &[OsString], stdin: &mut dyn Read) -> Result<String, String> {
    match parse_args(args).map_err(|error| error.to_string())? {
        Action::Help => Ok(help_text(&Paths::from_env())),
        Action::Version => Ok(version_text()),
        Action::Evaluate(batches) if batches.is_empty() => {
            let source = read_source(stdin).map_err(|error| error.to_string())?;
            render(&source)
        }
        Action::Evaluate(batches) => {
            let mut final_result = String::new();
            for batch in batches {
                let source = match batch {
                    Batch::Expression(source) => source,
                    Batch::ExpressionTooLong => return Err(CliError::ExpressionTooLong.to_string()),
                    Batch::File(path) => {
                        let mut file = fs::File::open(&path).map_err(|error| error.to_string())?;
                        read_source(&mut file).map_err(|error| error.to_string())?
                    }
                };
                final_result = render(&source)?;
            }
            Ok(final_result)
        }
    }
}

/// Read one whole source, bounded by the grammar's input cap.
///
/// The read stops one byte past the cap rather than running to the end of the
/// stream, so an over-long source is rejected while its writer is still open: a
/// pipe that nobody closes still gets a diagnostic instead of a wait. Exactly
/// [`MAX_INPUT_BYTES`] bytes are accepted. The bytes are then required to be
/// UTF-8, which is the same failure a whole-source read reports.
fn read_source(reader: &mut dyn Read) -> Result<String, CliError> {
    let limit = MAX_INPUT_BYTES as u64 + 1;
    let mut bytes: Vec<u8> = Vec::new();
    reader.take(limit).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(CliError::ExpressionTooLong);
    }
    String::from_utf8(bytes).map_err(|_| CliError::MalformedInput)
}

/// Render one source: the result and its LF, nothing for an empty expression, or
/// the diagnostic.
fn render(source: &str) -> Result<String, String> {
    match eval_display_detailed(source) {
        Ok(text) => Ok(if text.is_empty() {
            String::new()
        } else {
            format!("{text}\n")
        }),
        Err(EvalFailure::Grammar(GrammarError::EmptyExpression)) => Ok(String::new()),
        Err(failure) => Err(describe(&failure, source)),
    }
}

/// The reference wording for one failure.
fn describe(failure: &EvalFailure, source: &str) -> String {
    match failure {
        EvalFailure::IncompatibleUnits {
            span: _,
            source: from,
            target,
        } => format!(
            "cannot convert from {} to {}: units '{}' and '{}' are incompatible",
            unit_text(**from),
            unit_text(**target),
            from.unit().dimension().base_name(),
            target.unit().dimension().base_name(),
        ),
        EvalFailure::Grammar(error) => describe_grammar(error, source),
    }
}

/// The reference wording for one typed grammar failure.
///
/// The failure's span is dropped here on purpose: the diagnostic is the whole
/// message, and the core keeps the structured failure for callers that want it.
fn describe_grammar(error: &GrammarError, source: &str) -> String {
    match error {
        // Not reachable from `render`, which reports an empty expression as a
        // successful empty result; a nested empty program is still syntax.
        GrammarError::EmptyExpression
        | GrammarError::NonAsciiInput { .. }
        | GrammarError::UnexpectedCharacter { .. }
        | GrammarError::UnexpectedToken { .. }
        | GrammarError::UnexpectedEnd { .. }
        | GrammarError::UnexpectedCloseParenthesis { .. }
        | GrammarError::UnclosedParenthesis { .. }
        | GrammarError::IncompatibleUnits { .. }
        | GrammarError::MalformedProgram { .. } => String::from("unexpected input found"),
        GrammarError::InputTooLong { .. } => String::from("expression too long"),
        GrammarError::TooManyTokens { .. } => String::from("expression too complex"),
        GrammarError::NestingTooDeep { .. } => String::from("expression nested too deeply"),
        GrammarError::InvalidNumber { error, .. } => describe_number(error),
        GrammarError::UnknownUnit { span } => {
            format!("unknown identifier '{}'", span.text(source))
        }
        GrammarError::UnitExponentOutOfRange { .. } => String::from("unit exponent out of range"),
        GrammarError::ExponentOutOfRange { .. } => String::from("exponent out of range"),
        GrammarError::ExponentWithUnit { .. } => String::from("exponent has a unit"),
        GrammarError::NonIntegerExponent { .. } => String::from("non-integer exponent"),
        GrammarError::Arithmetic { error, .. } => describe_arithmetic(error),
    }
}

/// The reference wording for an exact number that is not representable.
fn describe_number(error: &ParseError) -> String {
    match error {
        ParseError::TooManySignificantDigits
        | ParseError::ExponentOutOfRange
        | ParseError::OutOfRange => String::from("number out of range"),
        ParseError::Empty
        | ParseError::InvalidCharacter(_)
        | ParseError::MissingDigits
        | ParseError::MalformedExponent => String::from("unexpected input found"),
    }
}

/// The reference wording for one exact arithmetic failure.
fn describe_arithmetic(error: &RationalError) -> String {
    match error {
        RationalError::DivideByZero => String::from("division by zero"),
        RationalError::ZeroToThePowerOfZero => {
            String::from("zero to the power of zero is undefined")
        }
        RationalError::OutOfRange => String::from("number out of range"),
        RationalError::ExponentOutOfRange => String::from("exponent out of range"),
    }
}

/// An operand's unit as it appears before the colon: the factors its target
/// asked for, its canonical symbols, or `unitless`.
///
/// This diagnostic names an alias of the minute in the plural, which is one place
/// the reference does not use the display's own spelling, but only in the last
/// factor of the numerator and only where that factor is written without an
/// exponent: `1 min + 1 kg` is `cannot convert from kg to mins`, `1 kg to minute`
/// is `... to minutes` and `1 kg to h*min` names `h mins`, while `1 kg to min*h`
/// still names `min h`, `1 kg to min/min` names `mins / min` and `1 kg to min^2`
/// names `min^2`. A successful `1 min` and `1 min to min` still render as `1 min`.
fn unit_text(quantity: Quantity) -> String {
    let text = quantity.display_unit();
    if text.is_empty() {
        return String::from("unitless");
    }
    match text.rsplit_once(" / ") {
        Some((numerator, denominator)) => {
            format!("{} / {denominator}", plural_last_factor(numerator))
        }
        None => plural_last_factor(&text),
    }
}

/// One numerator of a diagnostic label, with its last factor made plural.
///
/// The factors before it are returned as they came, so `min h` keeps the minute it
/// opens with and only `h min` ends up as `h mins`.
fn plural_last_factor(numerator: &str) -> String {
    match numerator.rsplit_once(' ') {
        Some((earlier, last)) => format!("{earlier} {}", minute_plural(last)),
        None => minute_plural(numerator),
    }
}

/// One factor of a diagnostic label, with an alias of the minute made plural.
///
/// Only a factor that is exactly a unit name can be the minute, so an exponent
/// written after it is left alone: `min^2` stays `min^2`. A name that is already
/// plural is left alone too, and every other factor is returned as it came,
/// aliases such as `hrs` and symbols such as `cm` included.
fn minute_plural(factor: &str) -> String {
    let is_minute = UnitId::resolve(factor).is_some_and(|unit| unit.definition().name == "minute");
    if is_minute && !factor.ends_with('s') {
        format!("{factor}s")
    } else {
        String::from(factor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unit::{Unit, UnitId};
    use std::io::Cursor;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn parse(list: &[&str]) -> Action {
        parse_args(&args(list)).expect("arguments should split")
    }

    /// One in-process session: exit code, stdout and stderr.
    fn session(list: &[&str], input: &str) -> (u8, String, String) {
        let mut stdin = Cursor::new(input.as_bytes().to_vec());
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = run(&args(list), &mut stdin, &mut stdout, &mut stderr);
        (
            code,
            String::from_utf8(stdout).expect("stdout is UTF-8"),
            String::from_utf8(stderr).expect("stderr is UTF-8"),
        )
    }

    fn expression(text: &str) -> Batch {
        Batch::Expression(String::from(text))
    }

    #[test]
    fn positionals_join_by_spaces_and_flush_before_each_switch() {
        assert_eq!(
            parse(&["1", "+", "1"]),
            Action::Evaluate(vec![expression("1 + 1")])
        );
        assert_eq!(
            parse(&["1", "+", "1", "-e", "2+2", "-f", "notes.txt", "3", "+", "3"]),
            Action::Evaluate(vec![
                expression("1 + 1"),
                expression("2+2"),
                Batch::File(PathBuf::from("notes.txt")),
                expression("3 + 3"),
            ])
        );
        // A switch first, and a switch last, both flush empty groups silently.
        assert_eq!(
            parse(&["-e", "1", "-e", "2"]),
            Action::Evaluate(vec![expression("1"), expression("2")])
        );
    }

    #[test]
    fn the_terminator_turns_every_remaining_argument_into_expression_text() {
        assert_eq!(
            parse(&["1", "--", "-1", "-", "2"]),
            Action::Evaluate(vec![expression("1 -1 - 2")])
        );
        assert_eq!(
            parse(&["--", "help", "--version"]),
            Action::Evaluate(vec![expression("help --version")])
        );
        // No batches at all means stdin is the source.
        assert_eq!(parse(&[]), Action::Evaluate(Vec::new()));
    }

    #[test]
    fn help_and_version_end_the_option_scan() {
        assert_eq!(parse(&["help"]), Action::Help);
        assert_eq!(parse(&["-h"]), Action::Help);
        assert_eq!(parse(&["--help"]), Action::Help);
        assert_eq!(parse(&["1", "+", "1", "--help", "2"]), Action::Help);
        assert_eq!(parse(&["-v"]), Action::Version);
        assert_eq!(parse(&["-V"]), Action::Version);
        assert_eq!(parse(&["--version"]), Action::Version);
        assert_eq!(parse(&["--version", "1+1"]), Action::Version);
    }

    #[test]
    fn only_the_reserved_switches_are_options() {
        assert_eq!(parse(&["-1+2"]), Action::Evaluate(vec![expression("-1+2")]));
        assert_eq!(
            parse(&["--nonsense"]),
            Action::Evaluate(vec![expression("--nonsense")])
        );
        assert_eq!(parse(&["-e=1"]), Action::Evaluate(vec![expression("-e=1")]));
    }

    #[test]
    fn reserved_switches_need_their_value() {
        assert_eq!(
            parse_args(&args(&["-e"])).unwrap_err().to_string(),
            "expected an expression"
        );
        assert_eq!(
            parse_args(&args(&["--eval"])).unwrap_err().to_string(),
            "expected an expression"
        );
        assert_eq!(
            parse_args(&args(&["-f"])).unwrap_err().to_string(),
            "expected a filename"
        );
        assert_eq!(
            parse_args(&args(&["--file"])).unwrap_err().to_string(),
            "expected a filename"
        );
        // The switch takes exactly one argument; the next one is positional.
        assert_eq!(
            parse(&["-e", "1+1", "2+2"]),
            Action::Evaluate(vec![expression("1+1"), expression("2+2")])
        );
    }

    #[test]
    fn the_help_text_names_the_three_directories() {
        let paths = Paths {
            config: PathBuf::from("/etc/fend"),
            state: PathBuf::from("/var/lib/fend"),
            cache: PathBuf::from("/var/cache/fend"),
        };
        assert_eq!(
            help_text(&paths),
            "For more information on how to use fend, please take a look at the manual:\n\
             https://printfn.github.io/fend/documentation/\n\
             \n\
             Version: 1.5.9\n\
             Config file: /etc/fend/config.toml\n\
             History file: /var/lib/fend/history\n\
             Cache directory: /var/cache/fend\n"
        );
        assert_eq!(version_text(), "1.5.9\n");
    }

    #[test]
    fn directory_settings_prefer_the_dedicated_variable() {
        let lookup = |name: &str| match name {
            "FEND_CONFIG_DIR" => Some(OsString::from("/cfg")),
            "FEND_STATE_DIR" => Some(OsString::from("/state")),
            "FEND_CACHE_DIR" => Some(OsString::from("/cache")),
            "XDG_CONFIG_HOME" => Some(OsString::from("/xdg/config")),
            "XDG_STATE_HOME" => Some(OsString::from("/xdg/state")),
            "XDG_CACHE_HOME" => Some(OsString::from("/xdg/cache")),
            "HOME" => Some(OsString::from("/home/tester")),
            _ => None,
        };
        assert_eq!(
            Paths::from_lookup(lookup),
            Paths {
                config: PathBuf::from("/cfg"),
                state: PathBuf::from("/state"),
                cache: PathBuf::from("/cache"),
            }
        );
        let xdg = |name: &str| match name {
            "XDG_CONFIG_HOME" => Some(OsString::from("/xdg/config")),
            "XDG_STATE_HOME" => Some(OsString::from("/xdg/state")),
            "XDG_CACHE_HOME" => Some(OsString::from("/xdg/cache")),
            "HOME" => Some(OsString::from("/home/tester")),
            _ => None,
        };
        assert_eq!(
            Paths::from_lookup(xdg),
            Paths {
                config: PathBuf::from("/xdg/config/fend"),
                state: PathBuf::from("/xdg/state/fend"),
                cache: PathBuf::from("/xdg/cache/fend"),
            }
        );
        let home = |name: &str| match name {
            "HOME" => Some(OsString::from("/home/tester")),
            // An empty setting is not a setting.
            "FEND_CONFIG_DIR" => Some(OsString::new()),
            _ => None,
        };
        assert_eq!(
            Paths::from_lookup(home),
            Paths {
                config: PathBuf::from("/home/tester/.config/fend"),
                state: PathBuf::from("/home/tester/.local/state/fend"),
                cache: PathBuf::from("/home/tester/.cache/fend"),
            }
        );
        assert_eq!(
            Paths::from_lookup(|_| None),
            Paths {
                config: PathBuf::from("fend"),
                state: PathBuf::from("fend"),
                cache: PathBuf::from("fend"),
            }
        );
    }

    #[test]
    fn stdin_is_the_source_when_no_batch_is_given() {
        assert_eq!(
            session(&[], "1 m to cm\n"),
            (0, String::from("100 cm\n"), String::new())
        );
        // A readable empty stdin is a success that prints nothing.
        assert_eq!(session(&[], ""), (0, String::new(), String::new()));
        // So is whitespace, which is no expression at all.
        assert_eq!(session(&[], "  \n\t"), (0, String::new(), String::new()));
    }

    #[test]
    fn only_the_final_result_reaches_stdout() {
        assert_eq!(
            session(&["1+1", "-e", "2+2"], ""),
            (0, String::from("4\n"), String::new())
        );
        assert_eq!(
            session(&["-e", "1+1", "-e", ""], ""),
            (0, String::new(), String::new())
        );
        assert_eq!(
            session(&["-e", "1 m to cm"], ""),
            (0, String::from("100 cm\n"), String::new())
        );
    }

    #[test]
    fn a_failure_stops_the_run_and_leaves_stdout_empty() {
        assert_eq!(
            session(&["-e", "1/0", "-e", "2+2"], ""),
            (1, String::new(), String::from("Error: division by zero\n"))
        );
        assert_eq!(
            session(&["-e", "2+2", "-e", "divisible"], ""),
            (
                1,
                String::new(),
                String::from("Error: unknown identifier 'divisible'\n")
            )
        );
    }

    #[test]
    fn an_over_long_positional_group_is_a_marker_at_its_own_slot() {
        let over = "1".to_string() + &" ".repeat(MAX_INPUT_BYTES);
        assert_eq!(over.len(), MAX_INPUT_BYTES + 1);
        assert_eq!(
            parse(&[&over, "-e", "3"]),
            Action::Evaluate(vec![Batch::ExpressionTooLong, expression("3")])
        );
        // The marker keeps the group's place in the run, so an earlier failure is
        // the one reported, whether the group ends the arguments or a switch does.
        assert_eq!(
            session(&["-e", "1/0", &over], ""),
            (1, String::new(), String::from("Error: division by zero\n"))
        );
        assert_eq!(
            session(&["-e", "1/0", &over, "-e", "3"], ""),
            (1, String::new(), String::from("Error: division by zero\n"))
        );
        // After a success it is the first failure, and nothing later runs.
        assert_eq!(
            session(&["-e", "3", &over, "-e", "4"], ""),
            (
                1,
                String::new(),
                String::from("Error: expression too long\n")
            )
        );
    }

    #[test]
    fn diagnostics_are_the_reference_wording() {
        let cases = [
            ("1 2", "unexpected input found"),
            ("(1+1", "unexpected input found"),
            ("1+1)", "unexpected input found"),
            ("2(3)", "unexpected input found"),
            ("mile", "unknown identifier 'mile'"),
            ("2 Km", "unknown identifier 'Km'"),
            ("1/0", "division by zero"),
            ("0^0", "zero to the power of zero is undefined"),
            ("2^33", "exponent out of range"),
            ("2 m^0.5", "non-integer exponent"),
            ("100000000000000000000", "number out of range"),
            ("1 m to s", "cannot convert from m to s: units 'meter' and 'second' are incompatible"),
            ("1 m + 1 g", "cannot convert from g to m: units 'kilogram' and 'meter' are incompatible"),
            ("2 m + 3", "cannot convert from unitless to m: units 'unitless' and 'meter' are incompatible"),
            ("1 m/s to kg", "cannot convert from m / s to kg: units 'meter / second' and 'kilogram' are incompatible"),
        ];
        for (source, message) in cases {
            let (code, stdout, stderr) = session(&["-e", source], "");
            assert_eq!(code, 1, "{source} should fail");
            assert_eq!(stdout, "", "{source} should print nothing");
            assert_eq!(stderr, format!("Error: {message}\n"), "{source}");
        }
    }

    #[test]
    fn the_failure_keeps_the_operand_units_for_the_cli() {
        // `+` names the right operand first, because that is the one that would
        // have to be converted into the left operand's unit.
        let failure = eval_display_detailed("1 m + 1 s").unwrap_err();
        let EvalFailure::IncompatibleUnits {
            span,
            source,
            target,
        } = failure
        else {
            panic!("expected an incompatible-units failure, got {failure:?}");
        };
        assert_eq!(span, crate::grammar::Span::new(4, 5));
        assert_eq!(source.unit(), Unit::single(UnitId::resolve("s").unwrap()));
        assert_eq!(target.unit(), Unit::single(UnitId::resolve("m").unwrap()));
        // A conversion names the expression first and its target second.
        let EvalFailure::IncompatibleUnits { source, target, .. } =
            eval_display_detailed("1 m to s").unwrap_err()
        else {
            panic!("expected an incompatible-units failure");
        };
        assert_eq!(source.unit(), Unit::single(UnitId::resolve("m").unwrap()));
        assert_eq!(target.unit(), Unit::single(UnitId::resolve("s").unwrap()));
        // The target keeps the factors it asked for, beside the unit it folds to.
        let EvalFailure::IncompatibleUnits { target, .. } =
            eval_display_detailed("1 s to m*m").unwrap_err()
        else {
            panic!("expected an incompatible-units failure");
        };
        assert_eq!(target.display_unit(), String::from("m m"));
        assert_eq!(
            target.unit(),
            Unit::single(UnitId::resolve("m").unwrap())
                .checked_pow(2)
                .unwrap()
        );
        // The core's own entry point still reports the span-only error.
        assert_eq!(
            crate::grammar::eval("1 m + 1 s").unwrap_err(),
            GrammarError::IncompatibleUnits {
                span: crate::grammar::Span::new(4, 5)
            }
        );
        // And a successful render is unchanged.
        assert_eq!(
            eval_display_detailed("1 m to cm").unwrap(),
            String::from("100 cm")
        );
    }
}
