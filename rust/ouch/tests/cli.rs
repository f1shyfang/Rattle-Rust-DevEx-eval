//! Command line tests: help/version aliases, argument checking, archive format
//! refusals and exit statuses, plus an end-to-end codec and file operation
//! smoke test.

mod common;

use std::ffi::OsString;

use ouch::cli;
use ouch::limits::{ARCHIVE_BUDGET, RAW_ENTRY_BUDGET};

/// Parse a pure command line, without touching the filesystem.
fn parse(items: &[&str]) -> ouch::Result<cli::Command> {
    let args: Vec<OsString> = items.iter().map(OsString::from).collect();
    cli::parse(&args)
}

/// Parse a pure command line that must be accepted.
fn parsed(items: &[&str]) -> cli::Command {
    parse(items).unwrap_or_else(|error| panic!("{items:?}: {error}"))
}

#[test]
fn version_aliases_print_the_compatibility_line() {
    for args in [&["--version"][..], &["-V"][..], &["version"][..]] {
        let outcome = cli::invoke(args);
        assert_eq!(outcome.code, 0, "args {args:?}");
        assert_eq!(outcome.stdout, "ouch 0.8.3\n", "args {args:?}");
        assert!(outcome.stderr.is_empty(), "args {args:?}");
    }
}

#[test]
fn help_aliases_print_usage_with_limits_and_statuses() {
    for args in [
        &["--help"][..],
        &["-h"][..],
        &["help"][..],
        &["compress", "--help"][..],
    ] {
        let outcome = cli::invoke(args);
        assert_eq!(outcome.code, 0, "args {args:?}");
        assert!(outcome.stdout.starts_with("ouch 0.8.3\n"), "args {args:?}");
        assert!(
            outcome.stdout.contains("Usage: ouch <command>"),
            "args {args:?}"
        );
        // Both ceilings are named in whole MiB, derived from the constants.
        assert_eq!(RAW_ENTRY_BUDGET, 32 * 1024 * 1024, "raw entry budget");
        assert_eq!(ARCHIVE_BUDGET, 64 * 1024 * 1024, "archive budget");
        assert!(
            outcome
                .stdout
                .contains(&format!("{} MiB raw", RAW_ENTRY_BUDGET / (1024 * 1024))),
            "raw entry budget: {}",
            outcome.stdout
        );
        assert!(
            outcome.stdout.contains(&format!(
                "{} MiB per archive",
                ARCHIVE_BUDGET / (1024 * 1024)
            )),
            "archive budget"
        );
        assert!(outcome.stdout.contains("32 MiB raw"), "32 MiB raw");
        assert!(outcome.stdout.contains("64 MiB per archive"), "64 MiB");
        assert!(outcome.stdout.contains("2  usage error"));
        assert!(outcome.stderr.is_empty(), "args {args:?}");
    }
}

#[test]
fn quiet_before_the_command_combines_with_quiet_after_it() {
    // Both leading spellings, trailing options and the two together agree.
    for args in [
        &["-q", "list", "a.tar"][..],
        &["--quiet", "list", "a.tar"][..],
        &["list", "a.tar", "-q"][..],
        &["list", "a.tar", "--quiet"][..],
        &["-q", "list", "a.tar", "--quiet"][..],
        &["--quiet", "-q", "list", "-q", "a.tar"][..],
    ] {
        match parse(args) {
            Ok(cli::Command::List { archive, quiet }) => {
                assert!(quiet, "args {args:?}");
                assert_eq!(archive, OsString::from("a.tar"), "args {args:?}");
            }
            other => panic!("args {args:?}: {other:?}"),
        }
    }

    // The leading run holds for the other commands too.
    assert_eq!(
        parsed(&["-q", "compress", "in.txt", "out.tar"]),
        cli::Command::Compress {
            inputs: vec![OsString::from("in.txt")],
            output: OsString::from("out.tar"),
            quiet: true,
        }
    );

    // A leading quiet token does not shadow help selection.
    assert_eq!(parsed(&["-q", "--help"]), cli::Command::Help);

    // `--` still ends option parsing: a later `-q` is the operand, not the option.
    assert_eq!(
        parsed(&["list", "--", "-q"]),
        cli::Command::List {
            archive: OsString::from("-q"),
            quiet: false,
        }
    );
    assert_eq!(
        parsed(&["-q", "list", "--", "-q"]),
        cli::Command::List {
            archive: OsString::from("-q"),
            quiet: true,
        }
    );

    // Quiet alone is not a command.
    for args in [&["-q"][..], &["--quiet"][..], &["-q", "--quiet"][..]] {
        match parse(args) {
            Err(error) => {
                assert!(error.is_usage(), "args {args:?}");
                assert_eq!(
                    error.to_string(),
                    "a command is required: compress, list or decompress",
                    "args {args:?}"
                );
            }
            other => panic!("args {args:?}: {other:?}"),
        }
    }
}

#[test]
fn missing_or_unknown_commands_are_usage_errors() {
    for args in [&[][..], &["frobnicate"][..]] {
        let outcome = cli::invoke(args);
        assert_eq!(outcome.code, 2, "args {args:?}");
        assert!(outcome.stdout.is_empty(), "args {args:?}");
        // One sentence per failure, with the program prefix and nothing else.
        assert!(outcome.stderr.starts_with("ouch: "), "args {args:?}");
        assert_eq!(outcome.stderr.lines().count(), 1, "args {args:?}");
        assert!(outcome.stderr.ends_with('\n'), "args {args:?}");
    }
    assert_eq!(
        cli::invoke(&[] as &[&str]).stderr,
        "ouch: a command is required: compress, list or decompress\n",
        "a missing command is one sentence, prefix included"
    );
    assert!(cli::invoke(&["frobnicate"])
        .stderr
        .contains("unknown command"));
}

#[test]
fn commands_check_arguments_then_refuse_unsupported_formats() {
    for args in [
        &["compress"][..],
        &["compress", "zip"][..],
        &["decompress"][..],
        &["decompress", "a", "b", "c"][..],
        &["list"][..],
        &["list", "a", "b"][..],
        &["deflate", "only-one"][..],
        &["inflate"][..],
        &["deflate", "a", "b", "c"][..],
    ] {
        let outcome = cli::invoke(args);
        assert_eq!(outcome.code, 2, "args {args:?}");
        assert!(outcome.stderr.starts_with("ouch: "), "args {args:?}");
        assert_eq!(outcome.stderr.lines().count(), 1, "args {args:?}");
        assert!(outcome.stdout.is_empty(), "args {args:?}");
    }

    // Every supported extension needs the new output directory: the option is
    // required, and a second positional operand is not a destination.
    for args in [
        &["decompress", "a.tar"][..],
        &["decompress", "a.tar.gz"][..],
        &["decompress", "a.tgz"][..],
        &["decompress", "a.gz"][..],
        &["decompress", "--dir", "out"][..],
        &["decompress", "a.tar", "-d", "out", "extra"][..],
        &["decompress", "a.tar", "positional"][..],
        &["decompress", "a.tar", "--dir"][..],
    ] {
        let outcome = cli::invoke(args);
        assert_eq!(outcome.code, 2, "args {args:?}: {}", outcome.stderr);
        assert!(outcome.stderr.starts_with("ouch: "), "args {args:?}");
        assert!(outcome.stdout.is_empty(), "args {args:?}");
    }

    let missing_dir = cli::invoke(&["decompress", "a.tar"]);
    assert!(
        missing_dir.stderr.contains("-d or --dir"),
        "{}",
        missing_dir.stderr
    );

    // An output with no supported suffix is a usage error: the caller named it.
    for args in [
        &["compress", "a.txt", "a.zip"][..],
        &["compress", "a.zip", "a.txt2"][..],
    ] {
        let outcome = cli::invoke(args);
        assert_eq!(outcome.code, 2, "args {args:?}");
        assert_eq!(
            outcome.stderr,
            "ouch: this subset handles only names that end in .tar, .tar.gz, .tgz or .gz\n",
            "args {args:?}"
        );
        assert!(outcome.stdout.is_empty(), "args {args:?}");
    }

    // An operand that is read keeps a data refusal: only the archive shape is
    // decided by a suffix, and a compress input is any ordinary name.
    for args in [
        &["decompress", "a.zip", "-d", "out"][..],
        &["list", "a.zip"][..],
        &["list", "a.tar.unknown"][..],
    ] {
        let outcome = cli::invoke(args);
        assert_eq!(outcome.code, 1, "args {args:?}");
        assert!(
            outcome
                .stderr
                .contains("only the .tar, .tar.gz, .tgz and .gz extensions are supported"),
            "args {args:?}: {}",
            outcome.stderr
        );
        assert!(outcome.stdout.is_empty(), "args {args:?}");
    }

    // A missing input is the operating system's own refusal, errno included.
    let missing = cli::invoke(&["compress", "absent.bin", "a.tar"]);
    assert_eq!(missing.code, 1);
    assert_eq!(missing.stdout, "");
    assert_eq!(
        missing.stderr,
        "ouch: a file call was refused (os error 2)\n"
    );

    // A recognised .gz member has no entries: one data sentence, nothing on
    // standard output.
    let outcome = cli::invoke(&["list", "a.gz"]);
    assert_eq!(outcome.code, 1);
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr,
        "ouch: a .gz member holds one file, and list shows a tar's entries\n"
    );
}

#[test]
fn deflate_and_inflate_roundtrip_through_the_command_line() {
    let fixture = common::Fixture::new("cli-roundtrip");
    let payload = common::sample_bytes(5000);
    let input = fixture.base.join("input.bin");
    let encoded = fixture.base.join("payload.deflate");
    let restored = fixture.base.join("restored.bin");
    std::fs::write(&input, &payload).unwrap();

    let outcome = cli::invoke(&[
        OsString::from("deflate"),
        input.clone().into_os_string(),
        encoded.clone().into_os_string(),
    ]);
    assert_eq!(outcome.code, 0, "stderr: {}", outcome.stderr);
    assert!(outcome.stdout.contains("deflated 5000 bytes"));

    let outcome = cli::invoke(&[
        OsString::from("inflate"),
        encoded.clone().into_os_string(),
        restored.clone().into_os_string(),
    ]);
    assert_eq!(outcome.code, 0, "stderr: {}", outcome.stderr);
    assert!(outcome.stdout.starts_with("inflated 5000 bytes from "));
    assert_eq!(std::fs::read(&restored).unwrap(), payload);

    // Publishing to a name that exists is refused, and the name keeps its bytes.
    let published = std::fs::read(&encoded).unwrap();
    let outcome = cli::invoke(&[
        OsString::from("deflate"),
        input.into_os_string(),
        encoded.clone().into_os_string(),
    ]);
    assert_eq!(outcome.code, 1);
    assert_eq!(
        outcome.stderr, "ouch: a file call was refused (os error 17)\n",
        "an existing output keeps the errno the file call reported"
    );
    assert_eq!(std::fs::read(&encoded).unwrap(), published);

    // No staging object survives any of the three runs.
    for entry in std::fs::read_dir(&fixture.base).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(
            !name.to_string_lossy().starts_with(".ouch-stage"),
            "staging file left behind: {name:?}"
        );
    }
    fixture.clear();
}

#[test]
fn inflate_rejects_trailing_input_through_the_command_line() {
    let fixture = common::Fixture::new("cli-trailing");
    let payload = common::sample_bytes(1024);
    let input = fixture.base.join("input.bin");
    let encoded = fixture.base.join("payload.deflate");
    std::fs::write(&input, &payload).unwrap();

    let outcome = cli::invoke(&[
        OsString::from("deflate"),
        input.clone().into_os_string(),
        encoded.clone().into_os_string(),
    ]);
    assert_eq!(outcome.code, 0, "stderr: {}", outcome.stderr);

    let mut padded = std::fs::read(&encoded).unwrap();
    padded.extend_from_slice(b"trailing");
    std::fs::write(&input, &padded).unwrap();

    let restored = fixture.base.join("restored.bin");
    let outcome = cli::invoke(&[
        OsString::from("inflate"),
        input.into_os_string(),
        restored.clone().into_os_string(),
    ]);
    assert_eq!(outcome.code, 1);
    assert!(outcome.stderr.contains("trailing data"));
    assert!(!restored.exists(), "a refused run writes nothing");
    fixture.clear();
}

#[test]
fn dir_spellings_parse_to_the_same_option() {
    let separated = cli::Command::Decompress {
        archive: OsString::from("a.tar"),
        dir: OsString::from("out"),
        quiet: false,
    };
    for args in [
        &["decompress", "a.tar", "--dir", "out"][..],
        &["decompress", "a.tar", "--dir=out"][..],
        &["decompress", "--dir=out", "a.tar"][..],
        &["d", "a.tar", "--dir=out"][..],
        &["d", "--dir", "out", "a.tar"][..],
        &["decompress", "a.tar", "-d", "out"][..],
    ] {
        assert_eq!(parsed(args), separated, "args {args:?}");
    }

    // `--` still ends option parsing, so a later `--dir=...` is an operand.
    assert!(parse(&["d", "a.tar", "--", "--dir=out"]).is_err());
    assert_eq!(
        parsed(&["d", "--dir=out", "--", "a.tar"]),
        separated,
        "an option before `--` is still an option"
    );

    // The duplicate and missing rules are the ones both spellings share.
    for args in [
        &["d", "a.tar", "--dir=one", "--dir=two"][..],
        &["d", "a.tar", "-d", "one", "--dir=two"][..],
        &["d", "a.tar", "--dir=one", "-d", "two"][..],
    ] {
        let error = parse(args).expect_err("a second directory");
        assert_eq!(error.exit_code(), 2, "args {args:?}");
        assert!(error.to_string().contains("only once"), "args {args:?}");
    }
    for args in [&["d", "a.tar", "--dir="][..], &["d", "a.tar", "--dir"][..]] {
        let error = parse(args).expect_err("a missing directory");
        assert_eq!(error.exit_code(), 2, "args {args:?}");
        assert!(
            error.to_string().contains("needs a directory"),
            "args {args:?}"
        );
    }

    // The option is still decompress-only, in either spelling.
    for args in [
        &["c", "in.txt", "out.tar", "--dir=out"][..],
        &["l", "a.tar", "--dir=out"][..],
    ] {
        let error = parse(args).expect_err("--dir is not theirs");
        assert_eq!(error.exit_code(), 2, "args {args:?}");
        assert!(error.to_string().contains("only valid for decompress"));
    }
}

#[test]
fn a_literal_dash_output_is_classified_as_a_usage_error() {
    // The suffix test runs on the operand the command line actually named, so a
    // literal `-q` after `--` is not the option and has no supported suffix.
    let outcome = cli::invoke(&["compress", "--", "in.txt", "-q"]);
    assert_eq!(outcome.code, 2);
    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr.lines().count(), 1);
    assert_eq!(
        outcome.stderr,
        "ouch: this subset handles only names that end in .tar, .tar.gz, .tgz or .gz\n",
        "a literal operand after `--` is judged as the output it names"
    );

    // Before `--` the same word is the option, so the output is missing.
    let outcome = cli::invoke(&["compress", "in.txt", "-q"]);
    assert_eq!(outcome.code, 2);
    assert!(outcome.stderr.contains("at least one input and one output"));
}
