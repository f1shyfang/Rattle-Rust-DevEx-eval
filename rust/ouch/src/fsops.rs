//! Descriptor-relative filesystem primitives.
//!
//! Everything here resolves names strictly below an already-open directory
//! descriptor, so a path can never be re-resolved through a different parent
//! after it was validated. Descriptors are owned (`OwnedFd`), never `unsafe`,
//! and dropped exactly once:
//!
//! * directory and file opens use `O_NOFOLLOW`, refusing symlinks;
//! * creation is exclusive (`O_EXCL` for files, `mkdirat` for directories) with
//!   restrictive staging modes (`0o600` files, `0o700` directories);
//! * a uniquely generated staging name that equals the destination leaf a caller
//!   is about to publish is skipped before it is created, by the inert
//!   [`same_name`] comparison;
//! * publication is a single `renameat2(..., RENAME_NOREPLACE)` and therefore
//!   atomic and non-clobbering;
//! * cleanup only ever removes objects this process created and still owns.

use std::ffi::{OsStr, OsString};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{self, AtFlags, FileType, Mode, OFlags, RenameFlags, CWD};
use rustix::io::Errno;

use crate::error::{Error, Result};
use crate::limits::{append_bounded, ByteBudget, IO_CHUNK};

/// Longest accepted single path component (`NAME_MAX`).
pub const MAX_NAME_LEN: usize = 255;

/// Mode used for staged directories: owner read, write and search only.
pub const STAGING_DIR_MODE: Mode = Mode::from_bits_truncate(0o700);

/// Mode used for staged files: owner read and write only.
pub const STAGING_FILE_MODE: Mode = Mode::from_bits_truncate(0o600);

const DIR_OPEN_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

const FILE_OPEN_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

const FILE_CREATE_FLAGS: OFlags = OFlags::WRONLY
    .union(OFlags::CREATE)
    .union(OFlags::EXCL)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

static NAME_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Why a single path component is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameRejection {
    /// The name has no bytes.
    Empty,
    /// The name is `.`.
    Dot,
    /// The name is `..`.
    DotDot,
    /// The name starts with `/`.
    Absolute,
    /// The name contains `/` and would resolve below another directory.
    Separator,
    /// The name contains a NUL byte.
    Nul,
    /// The name is longer than [`MAX_NAME_LEN`].
    TooLong,
}

impl NameRejection {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Empty => "name is empty",
            Self::Dot => "name is the current directory",
            Self::DotDot => "name is the parent directory",
            Self::Absolute => "name is absolute",
            Self::Separator => "name contains a path separator",
            Self::Nul => "name contains a NUL byte",
            Self::TooLong => "name is longer than 255 bytes",
        }
    }
}

/// Classify a single path component for descriptor-relative use.
///
/// This is a pure decision: it touches no filesystem state.
pub fn check_name(name: &OsStr) -> std::result::Result<(), NameRejection> {
    let bytes = name.as_bytes();
    if bytes.first() == Some(&b'/') {
        return Err(NameRejection::Absolute);
    }
    if bytes.is_empty() {
        return Err(NameRejection::Empty);
    }
    if bytes == b"." {
        return Err(NameRejection::Dot);
    }
    if bytes == b".." {
        return Err(NameRejection::DotDot);
    }
    if bytes.contains(&b'/') {
        return Err(NameRejection::Separator);
    }
    if bytes.contains(&0) {
        return Err(NameRejection::Nul);
    }
    if bytes.len() > MAX_NAME_LEN {
        return Err(NameRejection::TooLong);
    }
    Ok(())
}

/// Enforce [`check_name`] for a name that came from the command line.
pub fn checked_name(name: &OsStr) -> Result<()> {
    check_name(name).map_err(|rejection| {
        Error::usage(format!(
            "invalid path component {name:?}: {}",
            rejection.reason()
        ))
    })
}

/// Whether two names are the same component, byte for byte.
///
/// This is the whole rule staging uses to keep its own generated names away
/// from the destination leaf it will publish to. It is an inert predicate: it
/// reads the two names and touches no filesystem state, so it can be checked
/// without creating anything.
pub fn same_name(left: &OsStr, right: &OsStr) -> bool {
    left.as_bytes() == right.as_bytes()
}

/// Split a user path into the directory to open and the component inside it.
pub fn split_path(path: &Path) -> Result<(&Path, &OsStr)> {
    let name = path
        .file_name()
        .ok_or_else(|| Error::usage(format!("{}: not a file name", path.display())))?;
    checked_name(name)?;
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    Ok((parent, name))
}

/// A unique name for a scratch object: prefix, process id and a counter.
pub fn unique_name(prefix: &str) -> OsString {
    let n = NAME_COUNTER.fetch_add(1, Ordering::Relaxed);
    OsString::from(format!("{prefix}-{}-{n}", std::process::id()))
}

/// An owned directory descriptor.
pub struct DirFd {
    fd: OwnedFd,
}

impl std::fmt::Debug for DirFd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("DirFd").field(&self.fd).finish()
    }
}

impl DirFd {
    /// Open a directory by path without following a symlink in its last
    /// component.
    pub fn open_path(path: &Path) -> Result<Self> {
        let fd = fs::openat(CWD, path, DIR_OPEN_FLAGS, Mode::empty())
            .map_err(|errno| io_error(format!("open directory {}", path.display()), errno))?;
        Ok(Self { fd })
    }

    /// Open a directory inside `dir` without following symlinks.
    pub fn open_in(dir: &DirFd, name: &OsStr) -> Result<Self> {
        checked_name(name)?;
        let fd = fs::openat(dir.as_fd(), name, DIR_OPEN_FLAGS, Mode::empty())
            .map_err(|errno| io_error(format!("open directory {name:?}"), errno))?;
        Ok(Self { fd })
    }

    /// A second owned descriptor for the same directory.
    pub fn try_clone(&self) -> Result<Self> {
        let fd = rustix::io::dup(self.as_fd()).map_err(|errno| io_error("dup directory", errno))?;
        Ok(Self { fd })
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    /// Create a file exclusively with [`STAGING_FILE_MODE`].
    pub fn create_file(&self, name: &OsStr) -> Result<FileFd> {
        checked_name(name)?;
        let fd = fs::openat(self.as_fd(), name, FILE_CREATE_FLAGS, STAGING_FILE_MODE)
            .map_err(|errno| io_error(format!("create file {name:?}"), errno))?;
        Ok(FileFd { fd })
    }

    /// Open an existing regular file for reading without following symlinks.
    pub fn open_file(&self, name: &OsStr) -> Result<FileFd> {
        checked_name(name)?;
        let fd = fs::openat(self.as_fd(), name, FILE_OPEN_FLAGS, Mode::empty())
            .map_err(|errno| io_error(format!("open file {name:?}"), errno))?;
        Ok(FileFd { fd })
    }

    /// Create a directory with [`STAGING_DIR_MODE`], failing if it exists.
    pub fn create_dir(&self, name: &OsStr) -> Result<()> {
        checked_name(name)?;
        fs::mkdirat(self.as_fd(), name, STAGING_DIR_MODE)
            .map_err(|errno| io_error(format!("create directory {name:?}"), errno))
    }

    pub fn remove_file(&self, name: &OsStr) -> Result<()> {
        checked_name(name)?;
        fs::unlinkat(self.as_fd(), name, AtFlags::empty())
            .map_err(|errno| io_error(format!("remove file {name:?}"), errno))
    }

    pub fn remove_dir(&self, name: &OsStr) -> Result<()> {
        checked_name(name)?;
        fs::unlinkat(self.as_fd(), name, AtFlags::REMOVEDIR)
            .map_err(|errno| io_error(format!("remove directory {name:?}"), errno))
    }

    /// Atomically rename `from` in this directory to `to` in `target_dir`,
    /// refusing to replace an existing name.
    pub fn rename_noreplace(&self, from: &OsStr, target_dir: &DirFd, to: &OsStr) -> Result<()> {
        checked_name(from)?;
        checked_name(to)?;
        fs::renameat_with(
            self.as_fd(),
            from,
            target_dir.as_fd(),
            to,
            RenameFlags::NOREPLACE,
        )
        .map_err(|errno| rename_error(to, errno))
    }

    /// Atomically rename `from` to `to` inside this directory, refusing to
    /// replace an existing name.
    pub fn rename_noreplace_within(&self, from: &OsStr, to: &OsStr) -> Result<()> {
        self.rename_noreplace(from, self, to)
    }

    /// Metadata of `name`, without following a symlink. `None` if absent.
    pub fn stat_nofollow(&self, name: &OsStr) -> Result<Option<fs::Stat>> {
        checked_name(name)?;
        match fs::statat(self.as_fd(), name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => Ok(Some(stat)),
            Err(Errno::NOENT) => Ok(None),
            Err(errno) => Err(io_error(format!("stat {name:?}"), errno)),
        }
    }

    /// Metadata of `name`, without following a symlink, refusing an absent name
    /// with the operating system's own `ENOENT`.
    ///
    /// Nothing is invented about why the name could not be read: the errno the
    /// call reported is what the caller sees.
    pub fn stat_existing(&self, name: &OsStr) -> Result<fs::Stat> {
        checked_name(name)?;
        fs::statat(self.as_fd(), name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|errno| io_error(format!("stat {name:?}"), errno))
    }

    pub fn exists(&self, name: &OsStr) -> Result<bool> {
        Ok(self.stat_nofollow(name)?.is_some())
    }

    /// Device and inode of this directory, for identity comparisons.
    pub fn identity(&self) -> Result<(u64, u64)> {
        let stat = fs::fstat(self.as_fd()).map_err(|errno| io_error("fstat directory", errno))?;
        Ok((stat.st_dev, stat.st_ino))
    }

    /// Set the permission bits of this directory.
    pub fn set_mode(&self, mode: u32) -> Result<()> {
        fs::fchmod(self.as_fd(), Mode::from_bits_truncate(mode))
            .map_err(|errno| io_error("chmod directory", errno))
    }

    /// Permission bits of this directory.
    pub fn mode(&self) -> Result<u32> {
        let stat = fs::fstat(self.as_fd()).map_err(|errno| io_error("fstat directory", errno))?;
        Ok(stat.st_mode & 0o7777)
    }

    /// Remove an object this process created and still owns, ignoring errors.
    fn remove_quietly(&self, name: &OsStr, kind: OwnedKind) {
        let flags = match kind {
            OwnedKind::File => AtFlags::empty(),
            OwnedKind::Dir => AtFlags::REMOVEDIR,
        };
        let _ = fs::unlinkat(self.as_fd(), name, flags);
    }
}

/// An owned file descriptor.
pub struct FileFd {
    fd: OwnedFd,
}

impl std::fmt::Debug for FileFd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("FileFd").field(&self.fd).finish()
    }
}

impl FileFd {
    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    pub fn write_all(&self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            match rustix::io::write(self.as_fd(), data) {
                Ok(0) => return Err(Error::io("write", Errno::IO)),
                Ok(written) => data = &data[written..],
                Err(Errno::INTR) => continue,
                Err(errno) => return Err(io_error("write", errno)),
            }
        }
        Ok(())
    }

    /// Read the whole file into a buffer, rejecting it before allocating if its
    /// size does not fit the budget.
    pub fn read_to_end_bounded(&self, budget: ByteBudget) -> Result<Vec<u8>> {
        let stat = fs::fstat(self.as_fd()).map_err(|errno| io_error("fstat", errno))?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Err(Error::data("input is not a regular file".to_string()));
        }
        let declared = usize::try_from(stat.st_size)
            .map_err(|_| Error::data(format!("input size {} is not addressable", stat.st_size)))?;
        budget.check_len(declared)?;

        let mut bytes: Vec<u8> = Vec::with_capacity(declared);
        let mut chunk = vec![0u8; IO_CHUNK.min(budget.remaining()).max(1)];
        loop {
            match rustix::io::read(self.as_fd(), &mut chunk[..]) {
                Ok(0) => break,
                Ok(read) => append_bounded(&mut bytes, &budget, &chunk[..read])?,
                Err(Errno::INTR) => continue,
                Err(errno) => return Err(io_error("read", errno)),
            }
        }
        Ok(bytes)
    }

    pub fn sync(&self) -> Result<()> {
        fs::fsync(self.as_fd()).map_err(|errno| io_error("fsync", errno))
    }

    /// Read one chunk, retrying on interruption; `0` means end of file.
    pub fn read_some(&self, buffer: &mut [u8]) -> Result<usize> {
        loop {
            match rustix::io::read(self.as_fd(), &mut *buffer) {
                Ok(read) => return Ok(read),
                Err(Errno::INTR) => continue,
                Err(errno) => return Err(io_error("read", errno)),
            }
        }
    }

    /// Refuse anything that is not a regular file.
    pub fn check_regular(&self) -> Result<()> {
        let stat = fs::fstat(self.as_fd()).map_err(|errno| io_error("fstat", errno))?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Err(Error::data("input is not a regular file".to_string()));
        }
        Ok(())
    }

    /// Set the permission bits of this file.
    pub fn set_mode(&self, mode: u32) -> Result<()> {
        fs::fchmod(self.as_fd(), Mode::from_bits_truncate(mode))
            .map_err(|errno| io_error("chmod", errno))
    }

    /// Permission bits of this file.
    pub fn mode(&self) -> Result<u32> {
        let stat = fs::fstat(self.as_fd()).map_err(|errno| io_error("fstat", errno))?;
        Ok(stat.st_mode & 0o7777)
    }

    /// Size in bytes according to the descriptor.
    pub fn size(&self) -> Result<u64> {
        let stat = fs::fstat(self.as_fd()).map_err(|errno| io_error("fstat", errno))?;
        u64::try_from(stat.st_size)
            .map_err(|_| Error::data(format!("negative file size {}", stat.st_size)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnedKind {
    File,
    Dir,
}

/// A directory created by this process and owned by it.
///
/// Dropping it removes the objects it still owns, then the directory itself.
/// Objects it did not create are never touched: if a foreign entry remains, the
/// final `rmdir` fails and is ignored.
pub struct OwnedDir {
    parent: DirFd,
    name: OsString,
    dir: DirFd,
    owned: Vec<(OsString, OwnedKind)>,
    published: bool,
}

impl OwnedDir {
    /// Create `name` under `parent` with [`STAGING_DIR_MODE`] and open it.
    pub fn create(parent: &DirFd, name: &OsStr) -> Result<Self> {
        let parent = parent.try_clone()?;
        parent.create_dir(name)?;
        match DirFd::open_in(&parent, name) {
            Ok(dir) => Ok(Self {
                parent,
                name: name.to_owned(),
                dir,
                owned: Vec::new(),
                published: false,
            }),
            Err(error) => {
                parent.remove_quietly(name, OwnedKind::Dir);
                Err(error)
            }
        }
    }

    /// Create a uniquely named directory under `parent`.
    pub fn create_unique(parent: &DirFd, prefix: &str) -> Result<Self> {
        Self::create_unique_except(parent, prefix, None)
    }

    /// Create a uniquely named directory under `parent`, never using
    /// `reserved`.
    ///
    /// A generated name equal to `reserved` is skipped before anything is
    /// created, so staging can never occupy the destination leaf it will later
    /// publish to.
    pub fn create_unique_except(
        parent: &DirFd,
        prefix: &str,
        reserved: Option<&OsStr>,
    ) -> Result<Self> {
        let mut last = None;
        for _ in 0..64 {
            let name = unique_name(prefix);
            if reserved.is_some_and(|reserved| same_name(&name, reserved)) {
                continue;
            }
            match Self::create(parent, &name) {
                Ok(dir) => return Ok(dir),
                Err(error) if is_exists(&error) => last = Some(error),
                Err(error) => return Err(error),
            }
        }
        Err(last.unwrap_or_else(|| Error::data("could not create a unique scratch directory")))
    }

    pub fn dir(&self) -> &DirFd {
        &self.dir
    }

    pub fn name(&self) -> &OsStr {
        self.name.as_os_str()
    }

    /// Create an exclusively named file with [`STAGING_FILE_MODE`] and track it
    /// for cleanup.
    pub fn create_file(&mut self, name: &OsStr) -> Result<FileFd> {
        let file = self.dir.create_file(name)?;
        self.owned.push((name.to_owned(), OwnedKind::File));
        Ok(file)
    }

    /// Create a directory with [`STAGING_DIR_MODE`]. The returned value owns it
    /// and removes it when dropped; the parent never removes it on its behalf,
    /// so unknown contents can never be swept away.
    pub fn create_subdir(&self, name: &OsStr) -> Result<OwnedDir> {
        OwnedDir::create(&self.dir, name)
    }

    /// Give up ownership of `name`; used after a successful publication or an
    /// explicit removal.
    pub fn release(&mut self, name: &OsStr) {
        if let Some(index) = self.owned.iter().position(|(owned, _)| owned == name) {
            self.owned.remove(index);
        }
    }

    /// Atomically publish `from` as `to` inside this directory. On failure
    /// `from` stays owned and is removed when this value drops.
    pub fn publish(&mut self, from: &OsStr, to: &OsStr) -> Result<()> {
        self.dir.rename_noreplace_within(from, to)?;
        self.release(from);
        Ok(())
    }

    /// Names this directory still owns.
    pub fn owned_names(&self) -> impl Iterator<Item = &OsStr> {
        self.owned.iter().map(|(name, _)| name.as_os_str())
    }

    /// Atomically rename this directory to `to` inside its parent, refusing to
    /// replace an existing name.
    ///
    /// After a successful publication the value owns nothing: the tree moved
    /// with the directory, so dropping it removes no name.
    pub fn publish_into_parent(&mut self, to: &OsStr) -> Result<()> {
        self.parent.rename_noreplace_within(&self.name, to)?;
        self.published = true;
        self.owned.clear();
        Ok(())
    }
}

impl std::fmt::Debug for OwnedDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnedDir")
            .field("name", &self.name)
            .field("dir", &self.dir)
            .field("owned", &self.owned)
            .field("published", &self.published)
            .finish()
    }
}

impl Drop for OwnedDir {
    fn drop(&mut self) {
        if self.published {
            return;
        }
        for (name, kind) in self.owned.drain(..).rev() {
            self.dir.remove_quietly(&name, kind);
        }
        self.parent.remove_quietly(&self.name, OwnedKind::Dir);
    }
}

/// A staging file created exclusively in an existing directory.
///
/// It holds its own descriptor for that directory and removes the file on drop
/// unless it was published, so a failed publication never leaves a partial
/// output behind and never disturbs the name it refused to replace.
pub struct StagingFile {
    dir: DirFd,
    name: OsString,
    file: FileFd,
    owned: bool,
}

impl StagingFile {
    /// Create a uniquely named staging file with [`STAGING_FILE_MODE`].
    pub fn create(dir: &DirFd, prefix: &str) -> Result<Self> {
        let dir = dir.try_clone()?;
        let name = unique_name(prefix);
        let file = dir.create_file(&name)?;
        Ok(Self {
            dir,
            name,
            file,
            owned: true,
        })
    }

    pub fn name(&self) -> &OsStr {
        self.name.as_os_str()
    }

    pub fn file(&self) -> &FileFd {
        &self.file
    }

    pub fn write_all(&self, data: &[u8]) -> Result<()> {
        self.file.write_all(data)
    }

    pub fn sync(&self) -> Result<()> {
        self.file.sync()
    }

    /// Atomically move the staging file to `target` in the same directory,
    /// refusing to replace an existing name.
    pub fn publish(mut self, target: &OsStr) -> Result<()> {
        self.dir.rename_noreplace_within(&self.name, target)?;
        self.owned = false;
        Ok(())
    }

    /// Atomically move the staging file into another directory, refusing to
    /// replace an existing name.
    pub fn publish_into(mut self, target_dir: &DirFd, target: &OsStr) -> Result<()> {
        self.dir.rename_noreplace(&self.name, target_dir, target)?;
        self.owned = false;
        Ok(())
    }
}

impl Drop for StagingFile {
    fn drop(&mut self) {
        if self.owned {
            self.dir.remove_quietly(&self.name, OwnedKind::File);
        }
    }
}

fn io_error(context: impl Into<String>, errno: Errno) -> Error {
    Error::io(context, std::io::Error::from(errno))
}

/// Refuse `name` when it already exists.
///
/// The refusal is the errno the operating system uses for the condition,
/// `EEXIST`, kept typed: the sentence a failure prints names `(os error 17)`
/// and nothing is parsed out of a message. Callers use it to refuse an output
/// or destination before creating anything, which is the same answer the
/// no-replace publication would give later, only earlier.
pub fn refuse_existing(dir: &DirFd, name: &OsStr) -> Result<()> {
    if dir.exists(name)? {
        return Err(Error::io(
            format!("create {name:?}"),
            std::io::Error::from(Errno::EXIST),
        ));
    }
    Ok(())
}

fn rename_error(target: &OsStr, errno: Errno) -> Error {
    io_error(format!("rename to {target:?}"), errno)
}

fn is_exists(error: &Error) -> bool {
    match error {
        Error::Io { source, .. } => source.kind() == std::io::ErrorKind::AlreadyExists,
        Error::Usage(_) | Error::Data(_) => false,
    }
}
