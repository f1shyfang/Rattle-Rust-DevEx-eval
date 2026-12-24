//! End-to-end tests that drive the qsv binary over stdin and plain files for the
//! select and slice commands.

mod common;

use common::TestInput;
use std::io::Write;
use std::process::{Command, Stdio};

fn run_qsv(args: &[&str], stdin: &[u8]) -> (i32, Vec<u8>, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_qsv"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("qsv binary starts");
    // A command that rejects its arguments exits before reading stdin, so the
    // write may fail with a broken pipe; the exit status is what matters.
    let _ = child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(stdin);
    let output = child.wait_with_output().expect("qsv exits");
    (
        output.status.code().unwrap_or(-1),
        output.stdout,
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn stdout_of(args: &[&str], stdin: &[u8]) -> String {
    let (code, stdout, stderr) = run_qsv(args, stdin);
    assert_eq!(code, 0, "stderr: {stderr}");
    String::from_utf8(stdout).expect("stdout is text")
}

fn temp_input(name: &str, contents: &[u8]) -> TestInput {
    TestInput::new(name, contents).expect("temp input is written")
}

const TABLE: &[u8] = b"name,age,city\nada,36,paris\ngrace,45,london\n";

const TABBED: &[u8] = b"id\tname\tregion\n1\tnorth\tpine\n2\tsouth\tfern\n";

#[test]
fn selects_positions_names_and_the_last_column() {
    assert_eq!(
        stdout_of(&["select", "1,3"], TABLE),
        "name,city\nada,paris\ngrace,london\n"
    );
    assert_eq!(stdout_of(&["select", "age"], TABLE), "age\n36\n45\n");
    assert_eq!(stdout_of(&["select", "_"], TABLE), "city\nparis\nlondon\n");
}

#[test]
fn selects_forward_reverse_and_open_ranges() {
    assert_eq!(
        stdout_of(&["select", "2-3"], TABLE),
        "age,city\n36,paris\n45,london\n"
    );
    assert_eq!(
        stdout_of(&["select", "3-2"], TABLE),
        "city,age\nparis,36\nlondon,45\n"
    );
    assert_eq!(
        stdout_of(&["select", "2-"], TABLE),
        "age,city\n36,paris\n45,london\n"
    );
    // A selector that starts with "-" needs the option terminator in front.
    assert_eq!(stdout_of(&["select", "--", "-1"], TABLE), "name\nada\ngrace\n");
    assert_eq!(stdout_of(&["select", "1-1"], TABLE), "name\nada\ngrace\n");
}

#[test]
fn complements_in_input_order() {
    assert_eq!(
        stdout_of(&["select", "!2"], TABLE),
        "name,city\nada,paris\ngrace,london\n"
    );
    assert_eq!(stdout_of(&["select", "!2-3"], TABLE), "name\nada\ngrace\n");
}

#[test]
fn an_empty_complement_keeps_one_empty_field() {
    assert_eq!(stdout_of(&["select", "!1-"], TABLE), "\x22\x22\n\x22\x22\n\x22\x22\n");
}

#[test]
fn keeps_duplicates_in_written_order() {
    assert_eq!(
        stdout_of(&["select", "3,1,3"], TABLE),
        "city,name,city\nparis,ada,paris\nlondon,grace,london\n"
    );
}

#[test]
fn selects_without_headers_by_position() {
    assert_eq!(stdout_of(&["select", "-n", "2"], b"1,2\n3,4\n"), "2\n4\n");
    let (code, stdout, stderr) = run_qsv(&["select", "--no-headers", "name"], TABLE);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert_eq!(stderr, "select: a column name needs a header record\n");
}

#[test]
fn rejects_bad_selectors() {
    let (code, stdout, stderr) = run_qsv(&["select", "0"], TABLE);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert_eq!(
        stderr,
        "select: 0 is not a column position; positions start at 1\n"
    );

    let (code, stdout, stderr) = run_qsv(&["select", "4"], TABLE);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert_eq!(
        stderr,
        "select: column 4 is not in a record of 3 columns\n"
    );

    let (code, _, stderr) = run_qsv(&["select", "nope"], TABLE);
    assert_eq!(code, 1);
    assert_eq!(stderr, "select: no column is named nope\n");

    let (code, _, stderr) = run_qsv(&["select", "99999999999999999999999999"], TABLE);
    assert_eq!(code, 1);
    assert_eq!(
        stderr,
        "select: a number in the selection leaves the number type\n"
    );

    for selector in ["\x22quoted\x22", "/regex/", "name[2]", "1-2-3", ""] {
        let (code, stdout, stderr) = run_qsv(&["select", selector], TABLE);
        assert_eq!(code, 2, "selector {selector:?}: {stderr}");
        assert!(stdout.is_empty(), "selector {selector:?}");
        assert!(
            stderr.starts_with(&format!("error: invalid value '{selector}' for '<SELECTION>': ")),
            "selector {selector:?}: {stderr}"
        );
    }

    let (code, _, stderr) = run_qsv(&["select", "1-2-3"], TABLE);
    assert_eq!(code, 2);
    assert_eq!(
        stderr,
        "error: invalid value '1-2-3' for '<SELECTION>': unsupported selector; this rewrite reads positions, names, ranges and one leading !\n\nUsage: qsv select [OPTIONS] <SELECTION> [INPUT]\n\nFor more information, try '--help'.\n"
    );

    let (code, _, stderr) = run_qsv(&["select"], TABLE);
    assert_eq!(code, 2);
    assert_eq!(
        stderr,
        "error: the following required arguments were not provided:\n  <SELECTION>\n\nUsage: qsv select [OPTIONS] <SELECTION> [INPUT]\n\nFor more information, try '--help'.\n"
    );
}

#[test]
fn reports_empty_input() {
    let (code, stdout, stderr) = run_qsv(&["select", "1"], b"");
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert_eq!(stderr, "Input is empty.\n");
}

#[test]
fn keeps_complete_records_written_before_a_late_failure() {
    let input = b"a,b\n1,2\n3,4\n5\x226,7\n";

    let (code, stdout, stderr) = run_qsv(&["select", "1"], input);
    assert_eq!(code, 1);
    assert_eq!(String::from_utf8(stdout).expect("text"), "a\n1\n3\n");
    assert_eq!(
        stderr,
        "CSV error: record 4, byte offset 13: a quote inside an unquoted field\n"
    );

    let (code, stdout, stderr) = run_qsv(&["slice", "-s", "0", "-l", "2"], input);
    assert_eq!(code, 1);
    assert_eq!(String::from_utf8(stdout).expect("text"), "a,b\n1,2\n3,4\n");
    assert_eq!(
        stderr,
        "CSV error: record 4, byte offset 13: a quote inside an unquoted field\n"
    );
}

#[test]
fn slices_a_half_open_range_of_data_records() {
    assert_eq!(
        stdout_of(&["slice", "-s", "1", "-e", "2"], TABLE),
        "name,age,city\ngrace,45,london\n"
    );
    assert_eq!(
        stdout_of(&["slice", "--start=0", "--end=1"], TABLE),
        "name,age,city\nada,36,paris\n"
    );
    assert_eq!(
        stdout_of(&["slice", "-e", "1"], TABLE),
        "name,age,city\nada,36,paris\n"
    );
    assert_eq!(
        stdout_of(&["slice", "-l", "1"], TABLE),
        "name,age,city\nada,36,paris\n"
    );
    assert_eq!(
        stdout_of(&["slice", "-i", "1"], TABLE),
        "name,age,city\ngrace,45,london\n"
    );
    assert_eq!(stdout_of(&["slice", "-s", "2"], TABLE), "name,age,city\n");
    assert_eq!(stdout_of(&["slice", "-l", "0"], TABLE), "name,age,city\n");
    assert_eq!(
        stdout_of(&["slice", "--invert", "-s", "1", "-e", "2"], TABLE),
        "name,age,city\nada,36,paris\n"
    );
    assert_eq!(stdout_of(&["slice", "--invert"], TABLE), "name,age,city\n");
}

#[test]
fn a_headerless_slice_counts_every_record() {
    assert_eq!(
        stdout_of(&["slice", "-n", "-s", "1", "-l", "1"], b"1,2\n3,4\n5,6\n"),
        "3,4\n"
    );
    assert_eq!(stdout_of(&["slice", "-n", "-l", "0"], b"1,2\n"), "");
    assert_eq!(stdout_of(&["slice", "-n"], b""), "");
}

#[test]
fn drains_the_input_and_checks_quotes_on_skipped_rows() {
    let (code, stdout, stderr) = run_qsv(&["slice", "-s", "0", "-l", "1"], b"a\n1\n2\x22x\n");
    assert_eq!(code, 1);
    assert_eq!(String::from_utf8(stdout).expect("text"), "a\n1\n");
    assert_eq!(
        stderr,
        "CSV error: record 3, byte offset 5: a quote inside an unquoted field\n"
    );
}

#[test]
fn rejects_conflicting_and_backwards_bounds() {
    let cases: &[(&[&str], &str)] = &[
        (
            &["slice", "-i", "1", "-s", "0"],
            "slice: --index cannot be used with --start, --end or --len\n",
        ),
        (
            &["slice", "-i", "1", "-e", "2"],
            "slice: --index cannot be used with --start, --end or --len\n",
        ),
        (
            &["slice", "-i", "1", "-l", "1"],
            "slice: --index cannot be used with --start, --end or --len\n",
        ),
        (
            &["slice", "-e", "2", "-l", "1"],
            "slice: --end and --len cannot be used at the same time\n",
        ),
        (
            &["slice", "-s", "3", "-e", "1"],
            "slice: the range starts at 3 and ends before 1\n",
        ),
    ];
    for (args, expected) in cases {
        let (code, stdout, stderr) = run_qsv(args, TABLE);
        assert_eq!(code, 1, "args {args:?}: {stderr}");
        assert!(stdout.is_empty(), "args {args:?}");
        assert_eq!(&stderr, expected, "args {args:?}");
    }
}

#[test]
fn accepts_each_operand_at_its_upper_boundary() {
    assert_eq!(
        stdout_of(&["slice", "-s", "9223372036854775807"], TABLE),
        "name,age,city\n"
    );
    assert_eq!(
        stdout_of(&["slice", "-e", "9223372036854775807"], TABLE),
        "name,age,city\nada,36,paris\ngrace,45,london\n"
    );
    assert_eq!(
        stdout_of(&["slice", "-l", "9223372036854775807"], TABLE),
        "name,age,city\nada,36,paris\ngrace,45,london\n"
    );
    assert_eq!(
        stdout_of(&["slice", "-i", "9223372036854775807"], TABLE),
        "name,age,city\n"
    );

    // A valid operand still reaches the file, so an absent path is an input
    // failure and not a usage failure.
    for flag in ["-s", "-e", "-l", "-i"] {
        let (code, stdout, stderr) =
            run_qsv(&["slice", flag, "9223372036854775807", "/nonexistent/qsv/absent.csv"], b"");
        assert_eq!(code, 1, "flag {flag}: {stderr}");
        assert!(stdout.is_empty(), "flag {flag}");
        assert!(
            stderr.starts_with("Error: Failed to read from file "),
            "flag {flag}: {stderr}"
        );
    }
}

#[test]
fn rejects_oversized_operands_before_opening_the_input() {
    for (short, long) in [
        ("-s", "--start"),
        ("-e", "--end"),
        ("-l", "--len"),
        ("-i", "--index"),
    ] {
        let (code, stdout, stderr) = run_qsv(
            &["slice", short, "9223372036854775808", "/nonexistent/qsv/absent.csv"],
            b"",
        );
        assert_eq!(code, 2, "flag {short}: {stderr}");
        assert!(stdout.is_empty(), "flag {short}");
        assert_eq!(
            stderr,
            format!(
                "error: invalid value '9223372036854775808' for '{long}': expected a non-negative integer below 9223372036854775808\n\nUsage: qsv slice [OPTIONS] [INPUT]\n\nFor more information, try '--help'.\n"
            ),
            "flag {short}"
        );
    }
}

#[test]
fn reports_unparseable_numbers_as_usage_failures() {
    for args in [
        &["slice", "-s", "x"][..],
        &["slice", "-l", "1.5"][..],
        &["slice", "-e", "one"][..],
        &["slice", "--start="][..],
    ] {
        let (code, stdout, stderr) = run_qsv(args, TABLE);
        assert_eq!(code, 2, "args {args:?}: {stderr}");
        assert!(stdout.is_empty(), "args {args:?}");
        assert!(stderr.starts_with("error: "), "args {args:?}: {stderr}");
        assert!(
            stderr.contains("Usage: qsv slice [OPTIONS] [INPUT]"),
            "args {args:?}: {stderr}"
        );
    }
}

#[test]
fn rejects_duplicate_and_unsupported_options() {
    let (code, _, stderr) = run_qsv(&["slice", "-s", "1", "--start", "2"], TABLE);
    assert_eq!(code, 2);
    assert_eq!(
        stderr,
        "error: the argument '--start' cannot be used multiple times\n\nUsage: qsv slice [OPTIONS] [INPUT]\n\nFor more information, try '--help'.\n"
    );

    for args in [
        &["select", "1", "--flexible"][..],
        &["count", "--invert"][..],
        &["slice", "-t"][..],
        &["count", "--width"][..],
        &["count", "-V"][..],
    ] {
        let (code, stdout, stderr) = run_qsv(args, TABLE);
        assert_eq!(code, 2, "args {args:?}: {stderr}");
        assert!(stdout.is_empty(), "args {args:?}");
        assert!(
            stderr.starts_with("error: unexpected argument "),
            "args {args:?}: {stderr}"
        );
    }
}

#[test]
fn encodes_comma_and_lf_whatever_the_input_delimiter_is() {
    assert_eq!(stdout_of(&["select", "-d", "tab", "2"], TABBED), "name\nnorth\nsouth\n");
    assert_eq!(
        stdout_of(&["select", "--delimiter", "\\t", "3,1"], TABBED),
        "region,id\npine,1\nfern,2\n"
    );
    assert_eq!(
        stdout_of(&["select", "--delimiter=\t", "2-3"], TABBED),
        "name,region\nnorth,pine\nsouth,fern\n"
    );
    // A field that holds a comma is quoted, because the output delimiter is one.
    assert_eq!(
        stdout_of(&["select", "-d", "tab", "2"], b"a\tb\n1\tx,y\n"),
        "b\n\x22x,y\x22\n"
    );

    let tsv = temp_input("tabbed.tsv", TABBED);
    assert_eq!(
        stdout_of(&["select", "3,2", tsv.to_str().expect("path")], b""),
        "region,name\npine,north\nfern,south\n"
    );
    assert_eq!(
        stdout_of(&["slice", "-e", "1", tsv.to_str().expect("path")], b""),
        "id,name,region\n1,north,pine\n"
    );

    let ssv = temp_input("semicolon.ssv", b"a;b\n1;2\n");
    assert_eq!(
        stdout_of(&["slice", "-i", "0", ssv.to_str().expect("path")], b""),
        "a,b\n1,2\n"
    );
}

#[test]
fn terminates_options_with_a_double_dash() {
    assert_eq!(stdout_of(&["select", "-n", "--", "2"], b"1,2\n3,4\n"), "2\n4\n");
    assert_eq!(stdout_of(&["slice", "--", "-"], b""), "");
    assert_eq!(stdout_of(&["count", "--"], b"a\n1\n"), "1\n");
}

#[test]
fn prints_the_documented_help_and_version() {
    assert_eq!(
        stdout_of(&["-h"], b""),
        "\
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

Every command reads a plain CSV file, or standard input when the input is omitted or \x60-\x60.
The delimiter is a comma unless --delimiter says otherwise, or the input is named .tsv or .ssv.
Exit status is 0 for success, 1 for a failure and 2 for a misuse.
"
    );
    assert_eq!(stdout_of(&["--help"], b""), stdout_of(&["-h"], b""));

    assert_eq!(
        stdout_of(&["count", "-h"], b""),
        "\
qsv count: count the data records.

Usage: qsv count [OPTIONS] [INPUT]

Arguments:
  [INPUT]  A CSV file, or standard input when omitted or \x60-\x60

Options:
  -n, --no-headers       Count the first record too, since no record is the header
  -f, --flexible         Do not check that every record holds the first record's field count
  -d, --delimiter <ARG>  The field delimiter: one byte, \x60tab\x60, or \x60\\t\x60
  -h, --help             Print this help
"
    );
    assert_eq!(
        stdout_of(&["select", "--help"], b""),
        "\
qsv select: keep the named columns of every record.

Usage: qsv select [OPTIONS] <SELECTION> [INPUT]

Arguments:
  <SELECTION>  A comma-separated list of positions, names and ranges, optionally led by !
  [INPUT]      A CSV file, or standard input when omitted or \x60-\x60

Options:
  -n, --no-headers       Read the first record as data rather than as the header
  -d, --delimiter <ARG>  The field delimiter: one byte, \x60tab\x60, or \x60\\t\x60
  -h, --help             Print this help
"
    );
    assert_eq!(
        stdout_of(&["slice", "-h"], b""),
        "\
qsv slice: keep a range of the data records.

Usage: qsv slice [OPTIONS] [INPUT]

Arguments:
  [INPUT]  A CSV file, or standard input when omitted or \x60-\x60

Options:
  -s, --start <N>        The first data record to keep, zero-based (default 0)
  -e, --end <N>          The data record to stop before (default the end of the input)
  -l, --len <N>          How many data records to keep
  -i, --index <N>        Keep one data record; no other range option may be given
      --invert           Keep the records the range does not name
  -n, --no-headers       Read the first record as data rather than as the header
  -d, --delimiter <ARG>  The field delimiter: one byte, \x60tab\x60, or \x60\\t\x60
  -h, --help             Print this help
"
    );

    assert_eq!(stdout_of(&["-V"], b""), "qsv 30.0.0\n");
    assert_eq!(stdout_of(&["--version"], b""), "qsv 30.0.0\n");

    // Only the -h, --help, -V and --version flags exist, not help commands.
    for word in ["help", "version"] {
        let (code, stdout, stderr) = run_qsv(&[word], b"");
        assert_eq!(code, 2, "word {word}: {stderr}");
        assert!(stdout.is_empty(), "word {word}");
    }
}

#[test]
fn enforces_the_documented_caps() {
    let selector = format!("{}1", "1,".repeat(8 * 1024));
    let (code, stdout, stderr) = run_qsv(&["select", &selector], TABLE);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert_eq!(stderr, "select: the selection is longer than 16384 bytes\n");

    let entries = format!("{}1", "1,".repeat(4096));
    let (code, stdout, stderr) = run_qsv(&["select", &entries], TABLE);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert_eq!(
        stderr,
        "select: the selection projects more than 4096 entries\n"
    );

    let mut huge = Vec::with_capacity(8 * 1024 * 1024 + 16);
    huge.extend_from_slice(b"h\n");
    huge.extend(std::iter::repeat_n(b'x', 8 * 1024 * 1024 + 1));
    huge.push(b'\n');
    let (code, stdout, stderr) = run_qsv(&["select", "1"], &huge);
    assert_eq!(code, 1);
    assert_eq!(String::from_utf8(stdout).expect("text"), "h\n");
    assert_eq!(stderr, "CSV error: record 2 is longer than 8388608 bytes\n");
}
