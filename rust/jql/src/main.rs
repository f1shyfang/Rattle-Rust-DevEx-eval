//! jql - a bounded rewrite of the `jql` JSON query tool.
//!
//! The binary is a thin wrapper around [`cli`]: the JSON core ([`json`],
//! [`json_string`], [`render`]), the query grammar ([`query`]) and query
//! evaluation with selection rendering ([`select`]) are all driven from one
//! entry point that owns the transports, the bounds and the exit status.

use std::io::{self, Write};
use std::process::ExitCode;

mod cli;
// The JSON core keeps its documented interface, which the unit tests exercise
// in full and later stages consume, even where this binary needs less of it.
#[allow(dead_code)]
mod json;
#[allow(dead_code)]
mod json_string;
mod query;
#[allow(dead_code)]
mod render;
mod select;

fn main() -> ExitCode {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let stdout = io::stdout();
    let mut output = io::BufWriter::new(stdout.lock());
    let stderr = io::stderr();
    let mut errors = stderr.lock();
    let status = cli::run(
        std::env::args_os().skip(1),
        &mut input,
        &mut output,
        &mut errors,
    );
    let _ = output.flush();
    ExitCode::from(status)
}
