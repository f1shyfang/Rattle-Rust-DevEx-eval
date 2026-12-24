//! End-to-end tests that drive the qsv binary over stdin and plain files.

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

#[test]
fn counts_data_records_after_the_header() {
    assert_eq!(
        stdout_of(&["count"], b"name,age\nada,36\ngrace,45\n"),
        "2\n"
    );
}

#[test]
fn header_only_and_empty_input_count_zero() {
    assert_eq!(stdout_of(&["count"], b"name,age\n"), "0\n");
    assert_eq!(stdout_of(&["count"], b""), "0\n");
}

#[test]
fn no_headers_counts_every_record() {
    assert_eq!(
        stdout_of(&["count", "--no-headers"], b"1,2\r\n3,4\r\n"),
        "2\n"
    );
    assert_eq!(stdout_of(&["count", "-n"], b"1,2\r\n3,4\r\n"), "2\n");
}

#[test]
fn counts_quoted_multiline_records() {
    let input = b"a,b\n\x22x,y\x22,\x22line\nbreak\x22\n\x22tick\x22\x22quote\x22,z\n";
    assert_eq!(stdout_of(&["count"], input), "2\n");
}

#[test]
fn skips_blank_lines() {
    assert_eq!(stdout_of(&["count"], b"a,b\n\n1,2\n\n3,4\n"), "2\n");
}

#[test]
fn counts_arbitrary_bytes() {
    let input = [b'a', b',', 0x00, 0xFF, b'\n', b'b', b',', 0x00, b'\n'];
    assert_eq!(stdout_of(&["count"], &input), "1\n");
}

#[test]
fn drops_a_leading_bom() {
    let input = b"\xef\xbb\xbfa,b\n1,2\n";
    assert_eq!(stdout_of(&["count"], input), "1\n");
}

#[test]
fn rejects_ragged_records_unless_flexible() {
    let (code, stdout, stderr) = run_qsv(&["count"], b"a,b\n1,2,3\n");
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert_eq!(
        stderr,
        "CSV error: a record holds 3 fields where the first holds 2\n"
    );
    assert_eq!(stdout_of(&["count", "--flexible"], b"a,b\n1,2,3\n"), "1\n");
    assert_eq!(stdout_of(&["count", "-f"], b"a,b\n1,2,3\n"), "1\n");
}

#[test]
fn reports_malformed_quotes() {
    let (code, stdout, stderr) = run_qsv(&["count"], b"a,b\nab\x22c\n");
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert_eq!(
        stderr,
        "CSV error: record 2, byte offset 6: a quote inside an unquoted field\n"
    );

    let (code, _, stderr) = run_qsv(&["count"], b"a,b\n\x22unterminated\n");
    assert_eq!(code, 1);
    assert_eq!(
        stderr,
        "CSV error: record 2, byte offset 18: the input ends inside a quoted field\n"
    );
}

#[test]
fn accepts_every_delimiter_spelling() {
    let input = b"a\tb\n1\t2\n";
    for spelling in ["tab", "\\t", "\t"] {
        assert_eq!(
            stdout_of(&["count", "-d", spelling], input),
            "1\n",
            "spelling {spelling:?}"
        );
    }
    assert_eq!(stdout_of(&["count", "--delimiter=tab"], input), "1\n");
    assert_eq!(stdout_of(&["count", "-d", ";"], b"a;b\n1;2\n"), "1\n");
}

#[test]
fn rejects_a_delimiter_it_cannot_read() {
    let (code, stdout, stderr) = run_qsv(&["count", "-d", "ab"], b"");
    assert_eq!(code, 2);
    assert!(stdout.is_empty());
    assert_eq!(
        stderr,
        "error: invalid value 'ab' for '--delimiter': expected one byte, 'tab' or '\\t'\n\nUsage: qsv count [OPTIONS] [INPUT]\n\nFor more information, try '--help'.\n"
    );

    let (code, _, stderr) = run_qsv(&["count", "-d", "\x22"], b"");
    assert_eq!(code, 2);
    assert_eq!(
        stderr,
        "error: invalid value '\x22' for '--delimiter': the quote and the line ends are the reader's own syntax\n\nUsage: qsv count [OPTIONS] [INPUT]\n\nFor more information, try '--help'.\n"
    );

    // The argument text is interpolated literally, a raw LF included.
    let (code, _, stderr) = run_qsv(&["count", "-d", "\n"], b"");
    assert_eq!(code, 2);
    assert_eq!(
        stderr,
        "error: invalid value '\n' for '--delimiter': the quote and the line ends are the reader's own syntax\n\nUsage: qsv count [OPTIONS] [INPUT]\n\nFor more information, try '--help'.\n"
    );
}

#[test]
fn infers_delimiters_from_lowercase_extensions() {
    let tsv = temp_input("sample.tsv", b"a\tb\n1\t2\n");
    assert_eq!(
        stdout_of(&["count", tsv.to_str().expect("path is text")], b""),
        "1\n"
    );

    let ssv = temp_input("sample.ssv", b"a;b\n1;2\n");
    assert_eq!(
        stdout_of(&["count", ssv.to_str().expect("path is text")], b""),
        "1\n"
    );

    let upper = temp_input("UPPER.TSV", b"a,b\n1\t2,3\n");
    assert_eq!(
        stdout_of(&["count", upper.to_str().expect("path is text")], b""),
        "1\n"
    );
}

#[test]
fn counts_a_plain_file_argument() {
    let csv = temp_input("sample.csv", b"a,b\n1,2\n3,4\n");
    assert_eq!(
        stdout_of(&["count", csv.to_str().expect("path is text")], b""),
        "2\n"
    );
}

#[test]
fn missing_file_reports_an_io_failure() {
    let (code, stdout, stderr) = run_qsv(&["count", "/nonexistent/qsv/input.csv"], b"");
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(
        stderr.starts_with("Error: Failed to read from file /nonexistent/qsv/input.csv: "),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("os error"), "stderr: {stderr}");
    assert!(stderr.ends_with('\n'), "stderr: {stderr}");
}

#[test]
fn usage_failures_print_one_error_line_and_the_usage_line() {
    let (code, stdout, stderr) = run_qsv(&[], b"");
    assert_eq!(code, 2);
    assert!(stdout.is_empty());
    assert_eq!(
        stderr,
        "error: a command is required\n\nUsage: qsv <COMMAND> [OPTIONS] [ARGUMENTS]\n\nFor more information, try '--help'.\n"
    );

    let (code, _, stderr) = run_qsv(&["rows"], b"");
    assert_eq!(code, 2);
    assert_eq!(
        stderr,
        "error: unexpected argument 'rows' found; the commands are select, slice and count\n\nUsage: qsv <COMMAND> [OPTIONS] [ARGUMENTS]\n\nFor more information, try '--help'.\n"
    );

    let (code, _, stderr) = run_qsv(&["count", "--width"], b"");
    assert_eq!(code, 2);
    assert_eq!(
        stderr,
        "error: unexpected argument '--width' found\n\nUsage: qsv count [OPTIONS] [INPUT]\n\nFor more information, try '--help'.\n"
    );

    let (code, _, stderr) = run_qsv(&["count", "-n", "--no-headers"], b"");
    assert_eq!(code, 2);
    assert_eq!(
        stderr,
        "error: the argument '--no-headers' cannot be used multiple times\n\nUsage: qsv count [OPTIONS] [INPUT]\n\nFor more information, try '--help'.\n"
    );

    let (code, _, stderr) = run_qsv(&["slice", "-s"], b"");
    assert_eq!(code, 2);
    assert_eq!(
        stderr,
        "error: a value is required for '--start' but none was supplied\n\nUsage: qsv slice [OPTIONS] [INPUT]\n\nFor more information, try '--help'.\n"
    );

    let (code, _, stderr) = run_qsv(&["slice", "-s", "-1"], b"");
    assert_eq!(code, 2);
    assert_eq!(
        stderr,
        "error: a value is required for '--start' but none was supplied\n\nUsage: qsv slice [OPTIONS] [INPUT]\n\nFor more information, try '--help'.\n"
    );
}

#[test]
fn enforces_the_field_and_record_quotas() {
    let mut wide = String::new();
    for index in 0..4097 {
        if index > 0 {
            wide.push(',');
        }
        wide.push('f');
    }
    wide.push('\n');
    let (code, stdout, stderr) = run_qsv(&["count"], wide.as_bytes());
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert_eq!(stderr, "CSV error: record 1 holds more than 4096 fields\n");

    let mut huge = Vec::with_capacity(8 * 1024 * 1024 + 16);
    huge.extend_from_slice(b"h\n");
    huge.extend(std::iter::repeat_n(b'x', 8 * 1024 * 1024 + 1));
    huge.push(b'\n');
    let (code, stdout, stderr) = run_qsv(&["count"], &huge);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert_eq!(
        stderr,
        "CSV error: record 2 is longer than 8388608 bytes\n"
    );
}
