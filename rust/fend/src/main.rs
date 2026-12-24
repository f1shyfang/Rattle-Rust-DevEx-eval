//! Minimal entry point: hand the process's arguments and streams to the
//! command-line interface.
//!
//! Arguments are read as OS strings, so a non-UTF-8 argument is a diagnostic
//! rather than a panic; exit codes are the interface's.

use std::ffi::OsString;
use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    ExitCode::from(fend::cli::run(&args, &mut stdin, &mut stdout, &mut stderr))
}
