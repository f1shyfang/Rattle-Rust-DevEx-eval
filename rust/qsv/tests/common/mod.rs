//! Shared fixture for the qsv integration tests: a temporary input file that
//! owns its directory and removes both of them when it is dropped.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Each candidate name is `<PREFIX>-<pid>-<counter>` inside the temp directory.
const PREFIX: &str = "qsv-test";
/// The number of candidate names tried before giving up on an exclusive directory.
const ATTEMPTS: u32 = 64;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A temporary directory that removes itself, with its contents, when dropped.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates a fresh directory that this process owns exclusively.
    fn create() -> std::io::Result<Self> {
        let base = std::env::temp_dir();
        let mut last = None;
        for _ in 0..ATTEMPTS {
            let candidate = base.join(format!(
                "{PREFIX}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                builder.mode(0o700);
            }
            match builder.create(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    last = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last.unwrap_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "no unique temporary directory name",
            )
        }))
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A named input file inside a directory this value owns.
pub struct TestInput {
    _dir: TempDir,
    path: PathBuf,
}

impl TestInput {
    /// Creates `name` with `contents` inside a newly created temporary directory.
    pub fn new(name: &str, contents: &[u8]) -> std::io::Result<Self> {
        let dir = TempDir::create()?;
        let path = dir.path().join(name);
        let mut file = std::fs::File::create_new(&path)?;
        file.write_all(contents)?;
        drop(file);
        Ok(Self { _dir: dir, path })
    }

    /// The path as text, when it is valid UTF-8.
    pub fn to_str(&self) -> Option<&str> {
        self.path.to_str()
    }
}
