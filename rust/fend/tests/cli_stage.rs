//! Stage-four CLI examples, run against the built binary.
//!
//! These are the executable form of the interface contract: arguments in, exit
//! code plus bytes on the two streams out. Everything that needs a real process
//! -- exit codes, the operating system's file errors, argv that is not valid
//! UTF-8 -- is exercised here rather than in the library's own tests.
//!
//! Every run has a controlled environment: the `FEND_*` and `XDG_*` settings are
//! removed, and `HOME` is fixed, so the help text is deterministic.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use fend::MAX_INPUT_BYTES;

const BIN: &str = env!("CARGO_BIN_EXE_fend");

/// The help block the reference prints, with the three directories given.
const HELP: &str = "For more information on how to use fend, please take a look at the manual:\n\
https://printfn.github.io/fend/documentation/\n\
\n\
Version: 1.5.9\n\
Config file: /etc/fend/config.toml\n\
History file: /var/lib/fend/history\n\
Cache directory: /var/cache/fend\n";

/// One run: exit code, stdout bytes and stderr text.
struct Reply {
    code: i32,
    stdout: Vec<u8>,
    stderr: String,
}

impl Reply {
    /// Standard output as text, which every successful run is.
    fn out(&self) -> String {
        String::from_utf8(self.stdout.clone()).expect("stdout is UTF-8")
    }
}

/// Run the binary with `args`, `stdin` and the given environment additions.
fn run_os(args: &[&OsStr], stdin: &[u8], env: &[(&str, &str)]) -> Reply {
    let mut command = Command::new(BIN);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in [
        "FEND_CONFIG_DIR",
        "FEND_STATE_DIR",
        "FEND_CACHE_DIR",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ] {
        command.env_remove(name);
    }
    command.env("HOME", "/home/fend-test");
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command.spawn().expect("the binary starts");
    {
        let mut pipe = child.stdin.take().expect("stdin is piped");
        pipe.write_all(stdin).expect("stdin accepts input");
    }
    let output = child.wait_with_output().expect("the binary finishes");
    Reply {
        code: output
            .status
            .code()
            .expect("the binary exits with a code, not a signal"),
        stdout: output.stdout,
        stderr: String::from_utf8(output.stderr).expect("stderr is UTF-8"),
    }
}

/// Run with text arguments and no stdin.
fn run(args: &[&str]) -> Reply {
    let arguments: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    run_os(&arguments, b"", &[])
}

/// Run with text arguments and the given environment additions.
fn run_with_env(args: &[&str], env: &[(&str, &str)]) -> Reply {
    let arguments: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    run_os(&arguments, b"", env)
}

/// Start the binary with a piped stdin this test keeps writing to.
fn spawn() -> std::process::Child {
    let mut command = Command::new(BIN);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in [
        "FEND_CONFIG_DIR",
        "FEND_STATE_DIR",
        "FEND_CACHE_DIR",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ] {
        command.env_remove(name);
    }
    command.env("HOME", "/home/fend-test");
    command.spawn().expect("the binary starts")
}

/// A path in the target's scratch directory, unique to this test.
fn scratch(name: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    path.push(name);
    path
}

#[test]
fn the_original_smokes_still_hold() {
    let plain = run(&["-e", "0.1 + 0.2"]);
    assert_eq!(plain.code, 0);
    assert_eq!(plain.out(), "0.3\n");
    assert_eq!(plain.stderr, "");

    let units = run(&["-e", "1 m to cm"]);
    assert_eq!(units.code, 0);
    assert_eq!(units.out(), "100 cm\n");
    assert_eq!(units.stderr, "");
}

#[test]
fn stdin_is_read_as_one_whole_source() {
    let piped = run_os(&[], b"0.1 + 0.2", &[]);
    assert_eq!(piped.code, 0);
    assert_eq!(piped.out(), "0.3\n");

    // The source is taken whole, newline included.
    let trailing_newline = run_os(&[], b"1 m to cm\n", &[]);
    assert_eq!(trailing_newline.out(), "100 cm\n");

    // A readable empty stdin succeeds and prints nothing.
    let empty = run_os(&[], b"", &[]);
    assert_eq!(empty.code, 0);
    assert_eq!(empty.out(), "");
    assert_eq!(empty.stderr, "");
}

#[test]
fn positionals_join_and_only_the_final_result_is_emitted() {
    let joined = run(&["1", "+", "1"]);
    assert_eq!(joined.code, 0);
    assert_eq!(joined.out(), "2\n");

    let mixed = run(&["1+1", "-e", "2+2"]);
    assert_eq!(mixed.code, 0);
    assert_eq!(mixed.out(), "4\n");

    let trailing = run(&["1+1", "-e", "2+2", "3", "+", "3"]);
    assert_eq!(trailing.code, 0);
    assert_eq!(trailing.out(), "6\n");

    // An empty positional is still a part: it joins like any other and adds no
    // bytes of its own.
    let empty_part = run(&["", "1+1"]);
    assert_eq!(empty_part.code, 0);
    assert_eq!(empty_part.out(), "2\n");

    let lone = run(&[""]);
    assert_eq!(lone.code, 0);
    assert_eq!(lone.out(), "");

    // The positional group is evaluated first, so its failure stops the run
    // before the switch's expression runs.
    let stopped = run(&["1/0", "-e", "2+2"]);
    assert_eq!(stopped.code, 1);
    assert_eq!(stopped.out(), "");
    assert_eq!(stopped.stderr, "Error: division by zero\n");
}

#[test]
fn a_file_is_read_as_one_whole_source() {
    let path = scratch("stage4-source.fend");
    std::fs::write(&path, "1 m to cm\n").expect("the scratch file is written");
    let name = path.to_str().expect("the scratch path is UTF-8");

    let file = run(&["-f", name]);
    assert_eq!(file.code, 0);
    assert_eq!(file.out(), "100 cm\n");

    // Batches keep their encounter order around a file too.
    let mixed = run(&["2+2", "-f", name]);
    assert_eq!(mixed.code, 0);
    assert_eq!(mixed.out(), "100 cm\n");
}

#[test]
fn the_terminator_lets_negative_operands_through() {
    let negative = run(&["--", "-1", "-", "2"]);
    assert_eq!(negative.code, 0);
    assert_eq!(negative.out(), "-3\n");

    // Without the terminator an unknown flag-shaped argument is expression text
    // rather than an option.
    let bare = run(&["-1+2"]);
    assert_eq!(bare.code, 0);
    assert_eq!(bare.out(), "1\n");

    // After the terminator `help` is expression text, so it is not the help
    // action even though it is a help alias in option position.
    let after = run(&["--", "help"]);
    assert_eq!(after.code, 1);
    assert_eq!(after.out(), "");
    assert_eq!(after.stderr, "Error: unknown identifier 'help'\n");
}

#[test]
fn the_help_text_is_the_reference_block() {
    let settings = [
        ("FEND_CONFIG_DIR", "/etc/fend"),
        ("FEND_STATE_DIR", "/var/lib/fend"),
        ("FEND_CACHE_DIR", "/var/cache/fend"),
    ];
    for alias in [
        vec!["--help"],
        vec!["-h"],
        vec!["help"],
        vec!["1+1", "--help", "2"],
    ] {
        let reply = run_with_env(&alias, &settings);
        assert_eq!(reply.code, 0, "{alias:?} succeeds");
        assert_eq!(reply.out(), HELP, "{alias:?} prints the help block");
        assert_eq!(reply.stderr, "", "{alias:?} writes no diagnostic");
    }
}

#[test]
fn the_help_text_falls_back_to_the_user_directories() {
    let reply = run_with_env(
        &["--help"],
        &[("XDG_CONFIG_HOME", "/xdg/config"), ("HOME", "/home/tester")],
    );
    assert_eq!(reply.code, 0);
    let text = reply.out();
    assert!(text.contains("Config file: /xdg/config/fend/config.toml\n"));
    assert!(text.contains("History file: /home/tester/.local/state/fend/history\n"));
    assert!(text.contains("Cache directory: /home/tester/.cache/fend\n"));
}

#[test]
fn version_aliases_print_the_reference_version() {
    for alias in [vec!["-v"], vec!["-V"], vec!["--version"]] {
        let reply = run(&alias);
        assert_eq!(reply.code, 0, "{alias:?} succeeds");
        assert_eq!(reply.out(), "1.5.9\n", "{alias:?}");
        assert_eq!(reply.stderr, "", "{alias:?} writes no diagnostic");
    }
    // In option position the version action wins over anything that follows.
    let trailing = run(&["--version", "1+1"]);
    assert_eq!(trailing.code, 0);
    assert_eq!(trailing.out(), "1.5.9\n");
}

#[test]
fn reserved_switches_report_their_missing_value() {
    let cases = [
        ("-e", "Error: expected an expression\n"),
        ("--eval", "Error: expected an expression\n"),
        ("-f", "Error: expected a filename\n"),
        ("--file", "Error: expected a filename\n"),
    ];
    for (switch, message) in cases {
        let reply = run(&[switch]);
        assert_eq!(reply.code, 1, "{switch} fails");
        assert_eq!(reply.out(), "", "{switch} prints nothing");
        assert_eq!(reply.stderr, message, "{switch}");
    }
}

#[test]
fn a_missing_file_reports_the_operating_system_error() {
    let missing = scratch("stage4-missing-file.txt");
    let _ = std::fs::remove_file(&missing);
    let name = missing.to_str().expect("the scratch path is UTF-8");
    let reply = run(&["-f", name]);
    assert_eq!(reply.code, 1);
    assert_eq!(reply.out(), "");
    assert_eq!(
        reply.stderr,
        "Error: No such file or directory (os error 2)\n"
    );
}

#[test]
fn malformed_utf8_is_diagnosed_at_its_source() {
    let piped = run_os(&[], b"1 + \xff", &[]);
    assert_eq!(piped.code, 1);
    assert_eq!(piped.out(), "");
    assert_eq!(piped.stderr, "Error: stream did not contain valid UTF-8\n");

    let path = scratch("stage4-invalid-utf8.fend");
    std::fs::write(&path, [b'1', b' ', b'+', b' ', 0xff]).expect("the scratch file is written");
    let file = run(&["-f", path.to_str().expect("the scratch path is UTF-8")]);
    assert_eq!(file.code, 1);
    assert_eq!(file.out(), "");
    assert_eq!(file.stderr, "Error: stream did not contain valid UTF-8\n");
}

#[cfg(unix)]
#[test]
fn a_malformed_argument_is_diagnosed_separately_from_the_stream() {
    use std::os::unix::ffi::OsStrExt;

    let argument = OsStr::from_bytes(b"\xff");
    let reply = run_os(&[argument], b"", &[]);
    assert_eq!(reply.code, 1);
    assert_eq!(reply.out(), "");
    assert_eq!(reply.stderr, "Error: an argument is not valid UTF-8\n");
}

#[test]
fn a_successful_empty_final_expression_prints_nothing() {
    let reply = run(&["-e", "1+1", "-e", ""]);
    assert_eq!(reply.code, 0);
    assert_eq!(reply.out(), "");
    assert_eq!(reply.stderr, "");

    // stdin says the same thing: an empty source is no expression at all.
    let piped = run_os(&[], b"", &[]);
    assert_eq!(piped.code, 0);
    assert_eq!(piped.out(), "");
}

#[test]
fn diagnostics_are_the_reference_wording() {
    let cases = [
        ("1 2", "Error: unexpected input found\n"),
        ("2(3)", "Error: unexpected input found\n"),
        ("(1+1", "Error: unexpected input found\n"),
        ("1+1)", "Error: unexpected input found\n"),
        ("Km", "Error: unknown identifier 'Km'\n"),
        ("1/0", "Error: division by zero\n"),
        ("0^0", "Error: zero to the power of zero is undefined\n"),
        ("2^33", "Error: exponent out of range\n"),
        ("1e999", "Error: number out of range\n"),
        ("2 m^0.5", "Error: non-integer exponent\n"),
        (
            "1 m to s",
            "Error: cannot convert from m to s: units 'meter' and 'second' are incompatible\n",
        ),
        (
            "1 m + 1 s",
            "Error: cannot convert from s to m: units 'second' and 'meter' are incompatible\n",
        ),
        (
            "2 m + 3",
            "Error: cannot convert from unitless to m: units 'unitless' and 'meter' are incompatible\n",
        ),
    ];
    for (source, message) in cases {
        let reply = run(&["-e", source]);
        assert_eq!(reply.code, 1, "{source} fails");
        assert_eq!(reply.out(), "", "{source} prints nothing");
        assert_eq!(reply.stderr, message, "{source}");
    }
}

#[test]
fn every_admitted_space_separates_tokens() {
    // Space, tab, line feed, vertical tab, form feed and carriage return are all
    // whitespace to the lexer, so a source that mixes them is one expression.
    let source = "1\x0b+\x0c2\t*\r3\n";
    let reply = run(&["-e", source]);
    assert_eq!(reply.code, 0);
    assert_eq!(reply.out(), "7\n");
}

#[test]
fn the_three_limits_have_their_own_messages() {
    // 16385 bytes: one literal and 16384 spaces, one past the 16 KiB budget.
    let long = format!("1{}", " ".repeat(16 * 1024));
    assert_eq!(long.len(), 16 * 1024 + 1);
    let reply = run(&["-e", &long]);
    assert_eq!(reply.code, 1);
    assert_eq!(reply.stderr, "Error: expression too long\n");

    // 1025 unary minuses and one literal is 1026 tokens, past the 1024 cap.
    let complex = format!("{}1", "-".repeat(1025));
    let reply = run(&["-e", &complex]);
    assert_eq!(reply.code, 1);
    assert_eq!(reply.stderr, "Error: expression too complex\n");

    // 65 levels of parentheses around one sum, one past the 64-level cap.
    let nested = format!("{}1+1{}", "(".repeat(65), ")".repeat(65));
    let reply = run(&["-e", &nested]);
    assert_eq!(reply.code, 1);
    assert_eq!(reply.stderr, "Error: expression nested too deeply\n");
}

#[test]
fn arguments_stay_os_strings_until_they_are_needed() {
    // A file name that is not valid UTF-8 is still a diagnostic, not a panic,
    // and the message names the argument rather than the stream.
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let name: OsString = OsStr::from_bytes(b"stage4-\xfe.fend").to_os_string();
        let switch = OsStr::new("-f");
        let reply = run_os(&[switch, &name], b"", &[]);
        assert_eq!(reply.code, 1);
        assert_eq!(reply.out(), "");
        assert_eq!(reply.stderr, "Error: an argument is not valid UTF-8\n");
    }
}

#[test]
fn help_wins_over_version_whatever_their_order() {
    for arguments in [
        vec!["--version", "--help"],
        vec!["-v", "-h"],
        vec!["--help", "--version"],
        vec!["-h", "-V"],
        vec!["1+1", "--version", "--help"],
    ] {
        let reply = run(&arguments);
        assert_eq!(reply.code, 0, "{arguments:?} succeeds");
        assert!(
            reply.out().starts_with("For more information"),
            "{arguments:?}"
        );
        assert_eq!(reply.stderr, "", "{arguments:?} writes no diagnostic");
    }
    // Version still answers on its own, and neither alias is an option after the
    // terminator or where it is the value of a switch.
    assert_eq!(run(&["--version"]).out(), "1.5.9\n");
    assert_eq!(run(&["--version", "--"]).out(), "1.5.9\n");
    // `-h` would be `-1 h`, so a name outside the table shows the reading.
    let after = run(&["--", "-x"]);
    assert_eq!(after.code, 1);
    assert_eq!(after.stderr, "Error: unknown identifier 'x'\n");
    let argument = run(&["-e", "--help"]);
    assert_eq!(argument.code, 1);
    assert_eq!(argument.stderr, "Error: unknown identifier 'help'\n");
}

#[test]
fn conversion_chains_and_targets_reach_the_command_line() {
    let chained = run(&["-e", "1 m in cm in mm"]);
    assert_eq!(chained.out(), "1000 mm\n");
    let selected = run(&["-e", "1/3 m to fraction to cm"]);
    assert_eq!(selected.out(), "100/3 cm\n");
    // A target keeps the factors it was written with, in written order, repeats
    // and zero-power factors included.
    let zero_factor = run(&["-e", "1 m to cm^0*m"]);
    assert_eq!(zero_factor.out(), "1 cm^0 m\n");
    let repeated = run(&["-e", "1 m^2 to cm*cm"]);
    assert_eq!(repeated.out(), "10000 cm cm\n");
    let inches = run(&["-e", "1 m to in"]);
    assert_eq!(inches.out(), "approx. 39.3700787402 inches\n");
    // The inch is written out and agrees with the coefficient, so an explicit
    // `in` target is the same display as `inch`.
    let inch = run(&["-e", "1 inch to in"]);
    assert_eq!(inch.out(), "1 inch\n");
    let plural = run(&["-e", "2 in"]);
    assert_eq!(plural.out(), "2 inches\n");
    // A quantity that already carries a unit converts to the inch itself.
    let contextual = run(&["-e", "1 m in in"]);
    assert_eq!(contextual.out(), "approx. 39.3700787402 inches\n");
    // Mixed units add in the left display unit.
    let mixed = run(&["-e", "1 m + 1 cm"]);
    assert_eq!(mixed.out(), "1.01 m\n");
}

#[test]
fn an_over_long_stream_is_rejected_while_its_writer_is_open() {
    let mut child = spawn();
    let mut pipe = child.stdin.take().expect("stdin is piped");
    // One byte past the cap. The write lands in the pipe buffer, so it cannot
    // block on the child's read.
    let over = vec![b'1'; MAX_INPUT_BYTES + 1];
    pipe.write_all(&over).expect("stdin accepts input");
    // The writer is still open here: a read that ran to the end of the stream
    // would wait for a writer that never closes.
    let output = child.wait_with_output().expect("the binary finishes");
    // Close the child's end only once it has gone, so nothing is left dangling.
    drop(pipe);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    assert_eq!(
        String::from_utf8(output.stderr).expect("stderr is UTF-8"),
        "Error: expression too long\n"
    );
}

#[test]
fn a_source_at_the_cap_is_still_accepted() {
    let at_cap = format!("1{}", " ".repeat(MAX_INPUT_BYTES - 1));
    assert_eq!(at_cap.len(), MAX_INPUT_BYTES);
    // Through the stream, exactly at the bound, with the writer closed.
    let piped = run_os(&[], at_cap.as_bytes(), &[]);
    assert_eq!(piped.code, 0);
    assert_eq!(piped.out(), "1\n");
    // Through a positional group, exactly at the bound.
    let positional = run(&[&at_cap]);
    assert_eq!(positional.code, 0);
    assert_eq!(positional.out(), "1\n");
    // One byte past it in a positional group is over the bound, so the group is
    // marked rather than joined and the marker fails at the group's own slot.
    let first = "1".to_string() + &" ".repeat(MAX_INPUT_BYTES - 1);
    let over = run(&[&first, " "]);
    assert_eq!(over.code, 1);
    assert_eq!(over.out(), "");
    assert_eq!(over.stderr, "Error: expression too long\n");

    // The marker keeps that slot, whether the group ends at the last argument or
    // at a later switch: an earlier batch's failure is still the one reported.
    let oversized = format!("1{}", " ".repeat(MAX_INPUT_BYTES));
    assert_eq!(oversized.len(), MAX_INPUT_BYTES + 1);
    let group_last = run(&["-e", "1/0", &oversized]);
    assert_eq!(group_last.code, 1);
    assert_eq!(group_last.out(), "");
    assert_eq!(group_last.stderr, "Error: division by zero\n");
    let group_middle = run(&["-e", "1/0", &oversized, "-e", "3"]);
    assert_eq!(group_middle.code, 1);
    assert_eq!(group_middle.out(), "");
    assert_eq!(group_middle.stderr, "Error: division by zero\n");
    // After a success the marker is the first failure, and nothing after it runs.
    let after_success = run(&["-e", "3", &oversized, "-e", "4"]);
    assert_eq!(after_success.code, 1);
    assert_eq!(after_success.out(), "");
    assert_eq!(after_success.stderr, "Error: expression too long\n");
    let group_first = run(&[&oversized, "-e", "3"]);
    assert_eq!(group_first.code, 1);
    assert_eq!(group_first.stderr, "Error: expression too long\n");

    // The same bound holds for an explicit expression, and the refusal keeps the
    // batch's own slot: an earlier success or failure still comes first.
    let past_cap = "1".to_string() + &" ".repeat(MAX_INPUT_BYTES);
    assert_eq!(past_cap.len(), MAX_INPUT_BYTES + 1);
    let explicit = run(&["-e", &past_cap]);
    assert_eq!(explicit.code, 1);
    assert_eq!(explicit.out(), "");
    assert_eq!(explicit.stderr, "Error: expression too long\n");
    let after_failure = run(&["-e", "1/0", "-e", &past_cap]);
    assert_eq!(after_failure.stderr, "Error: division by zero\n");
    let before_failure = run(&["-e", &past_cap, "-e", "1/0"]);
    assert_eq!(before_failure.stderr, "Error: expression too long\n");
}

#[test]
fn number_syntax_is_reported_as_unexpected_input() {
    for source in ["3.", "1.e3", "1e", "1e+", "1..2"] {
        let reply = run(&["-e", source]);
        assert_eq!(reply.code, 1, "{source} fails");
        assert_eq!(reply.out(), "", "{source} prints nothing");
        assert_eq!(reply.stderr, "Error: unexpected input found\n", "{source}");
    }
}

#[test]
fn exponent_and_dimension_wording_follows_the_reference() {
    let cases = [
        // A dimensioned operand cannot be an exponent.
        ("2^(1 m)", "Error: exponent has a unit\n"),
        // A measured overflow while composing bounded quantities.
        ("1 m^32 * 1 m", "Error: unit exponent out of range\n"),
        // A written power past the cap in a conversion target is syntax.
        ("1 m to m^33", "Error: unexpected input found\n"),
        // The source keeps its own exponent wording.
        ("1 m^33", "Error: exponent out of range\n"),
        (
            "1 km/h to kg",
            "Error: cannot convert from km / h to kg: units 'meter / second' and 'kilogram' are incompatible\n",
        ),
        (
            "1 m + 1 g",
            "Error: cannot convert from g to m: units 'kilogram' and 'meter' are incompatible\n",
        ),
        // A fraction used as a factor is an unknown identifier.
        ("1 m to fraction^2", "Error: unknown identifier 'fraction'\n"),
        // The requested display keeps its preserved factors when it fails.
        (
            "1 s to cm^0*m",
            "Error: cannot convert from s to cm^0 m: units 'second' and 'meter' are incompatible\n",
        ),
        // Repeats and pairs that cancel are named as written, beside the
        // canonical dimension they fold into.
        (
            "1 s to m*m",
            "Error: cannot convert from s to m m: units 'second' and 'meter^2' are incompatible\n",
        ),
        (
            "1 m to h/h",
            "Error: cannot convert from m to h / h: units 'meter' and 'unitless' are incompatible\n",
        ),
        // A requested alias is kept, and the dimension is still its own.
        (
            "1 m to hrs",
            "Error: cannot convert from m to hrs: units 'meter' and 'second' are incompatible\n",
        ),
        // A trailing `in` after a quantity with a unit has no target.
        ("1 m in", "Error: unexpected input found\n"),
        ("1 in in", "Error: unexpected input found\n"),
    ];
    for (source, message) in cases {
        let reply = run(&["-e", source]);
        assert_eq!(reply.code, 1, "{source} fails");
        assert_eq!(reply.out(), "", "{source} prints nothing");
        assert_eq!(reply.stderr, message, "{source}");
    }
}

#[test]
fn minute_aliases_are_plural_in_the_incompatible_units_diagnostic() {
    // The one unit this diagnostic renames: a `+`/`-` operand names the minute in
    // the plural whichever side it is on, but only as the last factor of the
    // numerator and only where that factor is written without an exponent.
    let cases = [
        (
            "1 min + 1 kg",
            "Error: cannot convert from kg to mins: units 'kilogram' and 'second' are incompatible\n",
        ),
        (
            "1 kg to min",
            "Error: cannot convert from kg to mins: units 'kilogram' and 'second' are incompatible\n",
        ),
        (
            "1 kg to minute",
            "Error: cannot convert from kg to minutes: units 'kilogram' and 'second' are incompatible\n",
        ),
        (
            "1 kg to mins",
            "Error: cannot convert from kg to mins: units 'kilogram' and 'second' are incompatible\n",
        ),
        (
            "1 kg to min^2",
            "Error: cannot convert from kg to min^2: units 'kilogram' and 'second^2' are incompatible\n",
        ),
        // The rows below pin where the plural is applied: the last numerator
        // factor only, and only at exponent one.
        (
            "1 kg to min*h",
            "Error: cannot convert from kg to min h: units 'kilogram' and 'second^2' are incompatible\n",
        ),
        (
            "1 kg to h*min",
            "Error: cannot convert from kg to h mins: units 'kilogram' and 'second^2' are incompatible\n",
        ),
        (
            "1 kg to min/min",
            "Error: cannot convert from kg to mins / min: units 'kilogram' and 'unitless' are incompatible\n",
        ),
        (
            "1 m + 1 min",
            "Error: cannot convert from mins to m: units 'second' and 'meter' are incompatible\n",
        ),
        (
            "1 min to kg",
            "Error: cannot convert from mins to kg: units 'second' and 'kilogram' are incompatible\n",
        ),
        // Hours, symbols and every other unit keep their regular spelling.
        (
            "1 kg to h",
            "Error: cannot convert from kg to h: units 'kilogram' and 'second' are incompatible\n",
        ),
        (
            "1 m to hrs",
            "Error: cannot convert from m to hrs: units 'meter' and 'second' are incompatible\n",
        ),
        (
            "1 kg to cm",
            "Error: cannot convert from kg to cm: units 'kilogram' and 'meter' are incompatible\n",
        ),
        (
            "1 m/s to kg",
            "Error: cannot convert from m / s to kg: units 'meter / second' and 'kilogram' are incompatible\n",
        ),
    ];
    for (source, message) in cases {
        let reply = run(&["-e", source]);
        assert_eq!(reply.code, 1, "{source} fails");
        assert_eq!(reply.out(), "", "{source} prints nothing");
        assert_eq!(reply.stderr, message, "{source}");
    }

    // A successful render of the minute is untouched by that convention.
    for (source, result) in [
        ("1 min", "1 min\n"),
        ("1 min to min", "1 min\n"),
        ("2 min", "2 min\n"),
        ("1 min to s", "60 s\n"),
    ] {
        let reply = run(&["-e", source]);
        assert_eq!(reply.code, 0, "{source} succeeds");
        assert_eq!(reply.out(), result, "{source}");
        assert_eq!(reply.stderr, "", "{source}");
    }
}
