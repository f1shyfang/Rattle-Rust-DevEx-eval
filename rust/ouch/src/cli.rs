//! Command line surface: commands, aliases, options, help/version and
//! statuses.
//!
//! Statuses follow the compatibility line: `0` on success, `1` on a data or I/O
//! failure, `2` on a usage error. A successful pack or extract prints nothing; a
//! failure prints one sentence on standard error and nothing on standard
//! output, and a filesystem refusal keeps the errno the operating system
//! reported. Listing prints to standard output only. `deflate` and `inflate`
//! remain available as helpers over the stage 1 codec.
//!
//! The operand shape is decided by the file name alone: `.tar`, `.tar.gz`,
//! `.tgz` and `.gz`, where the last holds one regular file. Listing a standalone
//! member is a data refusal, because a member has no entries to print; an output
//! whose suffix is not one of the four is a usage error.
//!
//! `decompress` needs an explicit new output directory, given with `-d`,
//! `--dir` or `--dir=`, for every supported extension; a missing option or a
//! second positional operand is a usage error. The command never derives a
//! destination from the archive name, and a standalone member's file name inside
//! that directory is derived from the operand's basename minus `.gz`.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::archive;
use crate::codec::{self, LengthCheck};
use crate::error::{Error, Result};
use crate::fsops::{self, DirFd, StagingFile};
use crate::gzip;
use crate::limits::{
    ByteBudget, Limits, ARCHIVE_BUDGET, MAX_COMPONENT, MAX_ENTRIES, MAX_PATH_DEPTH,
    RAW_ENTRY_BUDGET,
};

/// Program name used in the compatibility version line.
pub const PROGRAM: &str = "ouch";
/// Compatibility version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Mebibyte, so the help text can name the archive bound as a whole number.
const MIB: usize = 1024 * 1024;

/// A parsed command line.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Version,
    Compress {
        inputs: Vec<OsString>,
        output: OsString,
        quiet: bool,
    },
    Decompress {
        archive: OsString,
        dir: OsString,
        quiet: bool,
    },
    List {
        archive: OsString,
        quiet: bool,
    },
    Deflate {
        input: OsString,
        output: OsString,
    },
    Inflate {
        input: OsString,
        output: OsString,
    },
}

/// The observable result of one invocation.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub code: u8,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    fn success(stdout: String) -> Self {
        Self {
            code: crate::error::EXIT_SUCCESS,
            stdout,
            stderr: String::new(),
        }
    }

    fn failure(error: Error) -> Self {
        // One sentence, whichever status it carries: the errno inside a
        // filesystem refusal is already part of that sentence.
        Self {
            code: error.exit_code(),
            stdout: String::new(),
            stderr: format!("{PROGRAM}: {error}\n"),
        }
    }
}

/// Parse arguments, run the command and capture what it printed.
pub fn invoke<S: AsRef<OsStr>>(args: &[S]) -> Outcome {
    let args: Vec<OsString> = args.iter().map(|arg| arg.as_ref().to_os_string()).collect();
    match parse(&args) {
        Ok(command) => match execute(&command) {
            Ok(stdout) => Outcome::success(stdout),
            Err(error) => Outcome::failure(error),
        },
        Err(error) => Outcome::failure(error),
    }
}

/// Run the command line `main` was given and return the process status.
pub fn main_entry() -> u8 {
    use std::io::Write;

    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let outcome = invoke(&args);
    if !outcome.stdout.is_empty() {
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(outcome.stdout.as_bytes());
        let _ = stdout.flush();
    }
    if !outcome.stderr.is_empty() {
        let mut stderr = std::io::stderr();
        let _ = stderr.write_all(outcome.stderr.as_bytes());
        let _ = stderr.flush();
    }
    outcome.code
}

/// Options accepted before `--`.
#[derive(Debug, Default)]
struct Options {
    help: bool,
    version: bool,
    quiet: bool,
    dir: Option<OsString>,
    positionals: Vec<OsString>,
}

impl Options {
    fn parse(args: &[OsString]) -> Result<Self> {
        let mut options = Self::default();
        let mut literal = false;
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let name = arg.as_os_str();
            let bytes = name.as_bytes();
            if literal {
                options.positionals.push(arg.clone());
                continue;
            }
            if bytes == b"--" {
                literal = true;
            } else if matches_help(name) {
                options.help = true;
            } else if matches_version(name) {
                options.version = true;
            } else if matches_quiet(name) {
                options.quiet = true;
            } else if name == "-d" || name == "--dir" {
                let value = iter.next().ok_or_else(|| {
                    Error::usage(format!("{} needs a directory", name.to_string_lossy()))
                })?;
                options.set_dir(value.clone())?;
            } else if let Some(value) = dir_equals(name) {
                if value.is_empty() {
                    return Err(Error::usage("--dir needs a directory".to_string()));
                }
                options.set_dir(value.to_os_string())?;
            } else if bytes.len() > 1 && bytes[0] == b'-' {
                return Err(Error::usage("that option is not supported"));
            } else {
                options.positionals.push(arg.clone());
            }
        }
        Ok(options)
    }

    /// Record the output directory, refusing a second one.
    fn set_dir(&mut self, value: OsString) -> Result<()> {
        if self.dir.is_some() {
            return Err(Error::usage("--dir may be given only once".to_string()));
        }
        self.dir = Some(value);
        Ok(())
    }

    fn reject_dir(&self, command: &str) -> Result<()> {
        match self.dir {
            Some(_) => Err(Error::usage(format!(
                "--dir is only valid for decompress, not {command}"
            ))),
            None => Ok(()),
        }
    }
}

/// Parse a command line, without touching the filesystem.
///
/// A leading run of `-q` or `--quiet` tokens is accepted before the command and
/// holds for it, exactly like the same options given after the command. Such a
/// run is not a command, so a line holding only quiet tokens is refused with the
/// same sentence an empty line is.
pub fn parse(args: &[OsString]) -> Result<Command> {
    let (leading_quiet, args) = split_leading_quiet(args);
    let (command, rest) = args
        .split_first()
        .ok_or_else(|| Error::usage("a command is required: compress, list or decompress"))?;

    if matches_help(command) {
        return no_extra_args(rest, Command::Help);
    }
    if matches_version(command) {
        return no_extra_args(rest, Command::Version);
    }

    let command = command
        .to_str()
        .ok_or_else(|| Error::usage("command is not valid UTF-8"))?;

    let mut options = Options::parse(rest)?;
    options.quiet |= leading_quiet;
    if options.help {
        return Ok(Command::Help);
    }
    if options.version {
        return Ok(Command::Version);
    }
    let positionals = &options.positionals;

    match command {
        "help" => no_extra_args(positionals, Command::Help),
        "version" => no_extra_args(positionals, Command::Version),
        "compress" | "c" => {
            options.reject_dir(command)?;
            if positionals.len() < 2 {
                return Err(Error::usage(
                    "compress takes at least one input and one output",
                ));
            }
            let (output, inputs) = positionals.split_last().expect("at least two positionals");
            Ok(Command::Compress {
                inputs: inputs.to_vec(),
                output: output.clone(),
                quiet: options.quiet,
            })
        }
        "decompress" | "d" => {
            let archive = match positionals.as_slice() {
                [archive] => archive,
                [] => return Err(Error::usage("decompress requires an archive")),
                _ => {
                    return Err(Error::usage(
                        "decompress takes exactly one archive; the output directory is given with -d or --dir",
                    ))
                }
            };
            let dir = options.dir.clone().ok_or_else(|| {
                Error::usage("decompress requires the new output directory, given with -d or --dir")
            })?;
            Ok(Command::Decompress {
                archive: archive.clone(),
                dir,
                quiet: options.quiet,
            })
        }
        "list" | "l" | "ls" => {
            options.reject_dir(command)?;
            match positionals.len() {
                1 => Ok(Command::List {
                    archive: positionals[0].clone(),
                    quiet: options.quiet,
                }),
                0 => Err(Error::usage("list requires an archive")),
                _ => Err(Error::usage("list takes exactly one archive")),
            }
        }
        "deflate" | "inflate" => {
            options.reject_dir(command)?;
            match positionals.as_slice() {
                [input, output] => Ok(if command == "deflate" {
                    Command::Deflate {
                        input: input.clone(),
                        output: output.clone(),
                    }
                } else {
                    Command::Inflate {
                        input: input.clone(),
                        output: output.clone(),
                    }
                }),
                _ => Err(Error::usage(format!(
                    "{command} takes exactly an input and an output path"
                ))),
            }
        }
        other => Err(Error::usage(format!("unknown command {other:?}"))),
    }
}

fn matches_help(arg: &OsStr) -> bool {
    arg == "-h" || arg == "--help"
}

fn matches_version(arg: &OsStr) -> bool {
    arg == "-V" || arg == "--version"
}

fn matches_quiet(arg: &OsStr) -> bool {
    arg == "-q" || arg == "--quiet"
}

/// The value of a `--dir=OUT` spelling, if the argument is one.
///
/// The value is the bytes after the `=`, so `--dir=OUT` names exactly the
/// directory `--dir OUT` does. An empty value is a missing one.
fn dir_equals(arg: &OsStr) -> Option<&OsStr> {
    const PREFIX: &[u8] = b"--dir=";
    let bytes = arg.as_bytes();
    if bytes.starts_with(PREFIX) {
        Some(OsStr::from_bytes(&bytes[PREFIX.len()..]))
    } else {
        None
    }
}

/// Split the run of `-q`/`--quiet` tokens that may precede the command.
fn split_leading_quiet(args: &[OsString]) -> (bool, &[OsString]) {
    let mut quiet = false;
    let mut rest = args;
    while let Some((first, tail)) = rest.split_first() {
        if !matches_quiet(first) {
            break;
        }
        quiet = true;
        rest = tail;
    }
    (quiet, rest)
}

fn no_extra_args(rest: &[OsString], command: Command) -> Result<Command> {
    if rest.is_empty() {
        Ok(command)
    } else {
        Err(Error::usage(format!("unexpected argument {:?}", rest[0])))
    }
}

fn execute(command: &Command) -> Result<String> {
    match command {
        Command::Help => Ok(help_text()),
        Command::Version => Ok(version_text()),
        Command::Compress {
            inputs,
            output,
            quiet,
        } => {
            archive::pack(inputs, Path::new(output), *quiet)?;
            Ok(String::new())
        }
        Command::Decompress {
            archive: name,
            dir,
            quiet,
        } => {
            archive::extract(Path::new(name), Path::new(dir), *quiet)?;
            Ok(String::new())
        }
        Command::List {
            archive: name,
            quiet,
        } => archive::list(Path::new(name), *quiet),
        Command::Deflate { input, output } => deflate_file(Path::new(input), Path::new(output)),
        Command::Inflate { input, output } => inflate_file(Path::new(input), Path::new(output)),
    }
}

fn deflate_file(input: &Path, output: &Path) -> Result<String> {
    let limits = Limits::default();
    let payload = read_payload(input, limits)?;
    let encoded = codec::deflate_raw(&payload, limits)?;
    publish(output, &encoded)?;
    Ok(format!(
        "deflated {} bytes to {} bytes in {}\n",
        payload.len(),
        encoded.len(),
        output.display()
    ))
}

fn inflate_file(input: &Path, output: &Path) -> Result<String> {
    let limits = Limits::default();
    let encoded = read_payload(input, limits)?;
    let check = LengthCheck {
        decoded: None,
        consumed: None,
        exact_input: true,
    };
    let inflated = codec::inflate_raw_checked(&encoded, limits, check)?;
    let decoded = inflated.len();
    let consumed = inflated.consumed();
    publish(output, inflated.bytes())?;
    Ok(format!(
        "inflated {decoded} bytes from {consumed} consumed input bytes into {}\n",
        output.display()
    ))
}

fn read_payload(path: &Path, limits: Limits) -> Result<Vec<u8>> {
    let (parent, name) = fsops::split_path(path)?;
    let dir = DirFd::open_path(parent)?;
    let file = dir.open_file(name)?;
    file.read_to_end_bounded(ByteBudget::new("raw entry", limits.raw_entry()))
}

fn publish(path: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let (parent, name) = fsops::split_path(path)?;
    let dir = DirFd::open_path(parent)?;
    let staging = StagingFile::create(&dir, ".ouch-stage")?;
    staging.write_all(bytes)?;
    staging.sync()?;
    staging.publish(name)?;
    Ok(path.to_path_buf())
}

fn version_text() -> String {
    format!("{PROGRAM} {VERSION}\n")
}

fn help_text() -> String {
    format!(
        "{PROGRAM} {VERSION}
Archive compression and decompression.

Usage: {PROGRAM} <command> [options] [arguments...]

Commands:
  compress|c <input>... <output>      Write an archive from the inputs
  list|l|ls <archive>                 List the entries of a tar archive
  decompress|d <archive> -d <dir>     Extract into a new directory, or one .gz
                                      member as one file inside it
  deflate <input> <output>            Encode a raw DEFLATE stream (helper)
  inflate <input> <output>            Decode a raw DEFLATE stream (helper)
  help                                Print this help
  version                             Print version information

Formats, decided by the output or archive name:
  .tar                                unstored ustar archive
  .tar.gz, .tgz                       one gzip member holding a ustar archive
  .gz                                 one gzip member holding one regular file

Options:
  -d, --dir <path>                    The new directory decompress publishes
      --dir=<path>                    The same option, value attached with `=`
  -q, --quiet                         Omit the Archive: line when listing
      --                              Treat every later argument as positional
  -h, --help                          Print this help
  -V, --version                       Print version information

Limits:
  raw entry                           {raw_entry} MiB raw, per file entry and per
                                      archive file read or written
  archive                             {archive} MiB per archive, decoded after
                                      gzip or generated before it
  gzip header metadata                {metadata} bytes, all optional fields together
  entries                             {entries}, implied directories included
  path depth                          {depth} components
  path component                      {component} bytes

Exit status:
  0  success
  1  data or I/O failure
  2  usage error

Output is deterministic: fixed header modes, owners and times, byte sorted
children and the command line order of the operands. A gzip member is framed
with a zero time stamp, no compression level hint, an unknown operating system
and the payload name as metadata only; it is read back as exactly one member,
whose CRC32 and ISIZE must match the decoded bytes, so surplus bytes and a second
member are refused. The tar a compressed archive carries may use the archive
budget, while the member around it stays inside the raw budget, so everything
written here can be read back here.

Only regular files and directories are stored or extracted; links, special files
and other archive formats are refused, and an existing output or destination is
never replaced. An output that would lie inside one of the trees being archived
is refused before anything is staged. decompress always publishes a new
directory, named by -d or --dir; without that option it is a usage error, and a
second positional operand is refused. A standalone .gz member publishes that
directory holding one regular file named from the archive operand's basename
without its .gz extension, which is checked by the basename policy like any
other name; FNAME is ignored. Listing a standalone member is a data refusal: it
has no entries. deflate and inflate accept raw DEFLATE streams without a zlib or
gzip wrapper and require the whole input to be consumed.
",
        raw_entry = RAW_ENTRY_BUDGET / MIB,
        metadata = gzip::METADATA_BUDGET,
        archive = ARCHIVE_BUDGET / MIB,
        entries = MAX_ENTRIES,
        depth = MAX_PATH_DEPTH,
        component = MAX_COMPONENT,
    )
}
