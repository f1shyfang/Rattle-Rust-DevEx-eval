//! Errors and process exit statuses.
//!
//! Statuses are fixed: `0` success, `1` data or I/O failure, `2` usage error.
//!
//! Every failure is rendered as one line, `ouch: <sentence>`. A filesystem
//! refusal keeps the errno the operating system reported, typed and never
//! parsed out of a message: [`Error::Io`] carries the
//! [`std::io::Error`] and the sentence names its `(os error N)` code, so a
//! destination that already exists reads `(os error 17)` and a missing name
//! reads `(os error 2)`.

use std::fmt;

/// The command succeeded.
pub const EXIT_SUCCESS: u8 = 0;
/// A data or I/O failure.
pub const EXIT_FAILURE: u8 = 1;
/// A usage error: unknown command, missing or invalid argument.
pub const EXIT_USAGE: u8 = 2;

/// A failure that carries its own exit status.
#[derive(Debug)]
pub enum Error {
    /// The command line was wrong.
    Usage(String),
    /// The bytes, lengths or limits made the operation impossible.
    Data(String),
    /// A filesystem operation failed.
    ///
    /// `context` records what was attempted, for diagnosis; the sentence the
    /// user sees is derived from the typed errno of `source`, not from the
    /// context and not from any message text.
    Io {
        context: String,
        source: std::io::Error,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn usage(message: impl Into<String>) -> Self {
        Self::Usage(message.into())
    }

    pub fn data(message: impl Into<String>) -> Self {
        Self::Data(message.into())
    }

    pub fn io(context: impl Into<String>, source: impl Into<std::io::Error>) -> Self {
        Self::Io {
            context: context.into(),
            source: source.into(),
        }
    }

    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) => EXIT_USAGE,
            Self::Data(_) | Self::Io { .. } => EXIT_FAILURE,
        }
    }

    pub fn is_usage(&self) -> bool {
        matches!(self, Self::Usage(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) | Self::Data(message) => f.write_str(message),
            Self::Io { source, .. } => match source.raw_os_error() {
                Some(errno) => write!(f, "a file call was refused (os error {errno})"),
                None => write!(f, "a file call was refused ({source})"),
            },
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Usage(_) | Self::Data(_) => None,
        }
    }
}
