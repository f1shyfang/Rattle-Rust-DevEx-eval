//! Deterministic ustar headers, canonical member paths and a bounded manifest
//! reader.
//!
//! # Round trip
//!
//! One archive entry is a `(kind, path, payload)` triple:
//!
//! * `kind` is a regular file or a directory;
//! * `path` is a canonical relative path: no leading `/`, no `.` or `..`
//!   component, no empty component, no trailing `/`, at most
//!   [`MAX_PATH_DEPTH`] components of at most [`MAX_COMPONENT`] bytes;
//! * `payload` is the exact file bytes, and empty for a directory.
//!
//! Writing and then reading preserves all three. Packing stores the payload
//! verbatim after the header, listing prints the path in header order with `/`
//! appended for a directory, and extraction creates the same kind at the same
//! relative path with the same bytes. Modes, owners and times are formatted
//! deterministically but are not part of the round trip.
//!
//! # Determinism
//!
//! Every field is either fixed (`mode` 0644/0755, `uid`/`gid` 0, `mtime` 0,
//! empty owner names) or derived from the path and payload, so the same inputs
//! always produce the same archive bytes. The header prefix/name split is the
//! leftmost split that fits, which is likewise a pure function of the path.
//!
//! # Reading
//!
//! Two ustar dialects are accepted, and the magic and version fields say which
//! one a header is: POSIX ustar (`"ustar\0" "00"`) and GNU tar
//! (`b"ustar  \0"`, that is magic `"ustar "` and version `" \0"`). Only the two
//! kinds this build stores are read: regular files (`0` or NUL) and directories
//! (`5`). GNU long-name, link, sparse, device and other extension types are
//! refused, as are base-256 numeric fields. Device numbers may be left empty,
//! because a device entry is refused whatever they say. Every offset, size,
//! padding run and end record is checked against the buffer before it is used.
//!
//! The two dialects differ where it matters: a GNU header keeps extension
//! fields where a POSIX header keeps its `prefix`, so the prefix is read only
//! for POSIX and a GNU name is never joined with bytes that mean something else.
//! GNU also records the file type in the mode field, so matching type bits are
//! accepted and normalised away while setuid, setgid and sticky never survive.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::error::{Error, Result};
use crate::limits::{Limits, MAX_COMPONENT, MAX_ENTRIES, MAX_PATH_DEPTH};

/// Length of one archive block in bytes.
pub const BLOCK: usize = 512;

/// Number of zero blocks written after the last entry.
pub const END_BLOCKS: usize = 2;

/// Width of the `name` field.
pub const NAME_LEN: usize = 100;

/// Width of the `prefix` field.
pub const PREFIX_LEN: usize = 155;

/// Permission bits written for a regular file.
pub const FILE_MODE: u32 = 0o644;

/// Permission bits written for a directory.
pub const DIR_MODE: u32 = 0o755;

/// Modification time written for every entry.
pub const FIXED_MTIME: u64 = 0;

const MODE_RANGE: std::ops::Range<usize> = 100..108;
const UID_RANGE: std::ops::Range<usize> = 108..116;
const GID_RANGE: std::ops::Range<usize> = 116..124;
const SIZE_RANGE: std::ops::Range<usize> = 124..136;
const MTIME_RANGE: std::ops::Range<usize> = 136..148;
const CHKSUM_RANGE: std::ops::Range<usize> = 148..156;
const TYPEFLAG: usize = 156;
const LINKNAME_RANGE: std::ops::Range<usize> = 157..257;
const MAGIC_RANGE: std::ops::Range<usize> = 257..263;
const VERSION_RANGE: std::ops::Range<usize> = 263..265;
const UNAME_RANGE: std::ops::Range<usize> = 265..297;
const GNAME_RANGE: std::ops::Range<usize> = 297..329;
const DEVMAJOR_RANGE: std::ops::Range<usize> = 329..337;
const DEVMINOR_RANGE: std::ops::Range<usize> = 337..345;
const PREFIX_RANGE: std::ops::Range<usize> = 345..500;

/// What an entry is. Only these two kinds exist in this build.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EntryKind {
    /// A regular file with a payload.
    File,
    /// A directory with an empty payload.
    Dir,
}

impl EntryKind {
    /// Octal type flag stored in the header.
    pub const fn typeflag(self) -> u8 {
        match self {
            Self::File => b'0',
            Self::Dir => b'5',
        }
    }

    /// Spelling used in messages.
    pub const fn label(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Dir => "directory",
        }
    }
}

/// A canonical relative archive path.
///
/// The bytes are validated once, at construction, and never re-normalised, so
/// a member path cannot change meaning between validation and use.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemberPath {
    bytes: Vec<u8>,
}

impl MemberPath {
    /// Validate `bytes` as a canonical relative member path.
    ///
    /// Pure: no filesystem access, no allocation beyond the copy.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.is_empty() {
            return Err(Error::data("member path is empty".to_string()));
        }
        if bytes[0] == b'/' {
            return Err(Error::data(format!(
                "member path {:?} is absolute",
                path_text(bytes)
            )));
        }
        if bytes[bytes.len() - 1] == b'/' {
            return Err(Error::data(format!(
                "member path {:?} ends with a separator",
                path_text(bytes)
            )));
        }
        let mut depth = 0usize;
        for part in bytes.split(|byte| *byte == b'/') {
            if part.is_empty() {
                return Err(Error::data(format!(
                    "member path {:?} has an empty component",
                    path_text(bytes)
                )));
            }
            if part == b".".as_slice() || part == b"..".as_slice() {
                return Err(Error::data(format!(
                    "member path {:?} has a relative component",
                    path_text(bytes)
                )));
            }
            if part.contains(&0) {
                return Err(Error::data(format!(
                    "member path {:?} has a NUL byte",
                    path_text(bytes)
                )));
            }
            if part.len() > MAX_COMPONENT {
                return Err(Error::data(format!(
                    "member path {:?} has a component longer than {MAX_COMPONENT} bytes",
                    path_text(bytes)
                )));
            }
            depth += 1;
        }
        if depth > MAX_PATH_DEPTH {
            return Err(Error::data(format!(
                "member path {:?} is deeper than {MAX_PATH_DEPTH} components",
                path_text(bytes)
            )));
        }
        Ok(Self {
            bytes: bytes.to_vec(),
        })
    }

    /// Canonicalise a command line operand's source path.
    ///
    /// Leading `/`, empty components and `./` are dropped; a `..` component, an
    /// empty result and a path that breaks the format limits are usage errors,
    /// decided purely from the bytes. The result is where the operand's bytes are
    /// read from, not the name they are stored under: [`Self::operand_root`]
    /// derives that from the final component.
    pub fn from_operand(path: &Path) -> Result<Self> {
        let raw = path.as_os_str().as_bytes();
        let mut canonical: Vec<u8> = Vec::with_capacity(raw.len());
        for part in raw.split(|byte| *byte == b'/') {
            if part.is_empty() || part == b".".as_slice() {
                continue;
            }
            if part == b"..".as_slice() {
                return Err(Error::usage(format!(
                    "input {:?} contains a parent component",
                    path
                )));
            }
            if !canonical.is_empty() {
                canonical.push(b'/');
            }
            canonical.extend_from_slice(part);
        }
        if canonical.is_empty() {
            return Err(Error::usage(format!(
                "input {:?} has no path components",
                path
            )));
        }
        Self::parse(&canonical).map_err(|error| Error::usage(format!("input {:?}: {error}", path)))
    }

    /// The archive root an explicit operand's tree is stored under.
    ///
    /// The operand is checked as a source path first, with exactly the rules
    /// [`Self::from_operand`] applies, and the member identity is then its final
    /// component: the directory components only say where the bytes are read
    /// from. So `folder/sub` and `folder/sub/file` store `sub` and `file`, while
    /// `folder` stores `folder`.
    pub fn operand_root(path: &Path) -> Result<Self> {
        let canonical = Self::from_operand(path)?;
        let bytes = canonical.bytes();
        let leaf = match bytes.iter().rposition(|byte| *byte == b'/') {
            Some(index) => &bytes[index + 1..],
            None => bytes,
        };
        Self::parse(leaf).map_err(|error| Error::usage(format!("input {:?}: {error}", path)))
    }

    /// The path bytes, without a trailing separator.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Number of components.
    pub fn depth(&self) -> usize {
        self.bytes.iter().filter(|byte| **byte == b'/').count() + 1
    }

    /// The bytes of the containing directory, empty for a top-level entry.
    pub fn parent(&self) -> &[u8] {
        match self.bytes.iter().rposition(|byte| *byte == b'/') {
            Some(index) => &self.bytes[..index],
            None => &[],
        }
    }

    /// Extend this path with one child name.
    pub fn join(&self, name: &OsStr) -> Result<Self> {
        let part = name.as_bytes();
        let mut bytes = Vec::with_capacity(self.bytes.len() + 1 + part.len());
        bytes.extend_from_slice(&self.bytes);
        bytes.push(b'/');
        bytes.extend_from_slice(part);
        Self::parse(&bytes)
    }

    /// Human readable form for messages and listings.
    pub fn text(&self) -> String {
        escape_bytes(&self.bytes, false)
    }
}

/// Render bytes for a message or a listing line.
///
/// Control bytes are escaped so a hostile name cannot move the cursor or forge
/// a line; every other byte is passed through, decoded as UTF-8 when possible.
pub fn escape_bytes(bytes: &[u8], quote: bool) -> String {
    let mut out = String::with_capacity(bytes.len());
    for ch in String::from_utf8_lossy(bytes).chars() {
        let code = ch as u32;
        match ch {
            '\\' if quote => out.push_str("\\\\"),
            '"' if quote => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ if code < 0x20 || code == 0x7f => out.push_str(&format!("\\x{code:02x}")),
            _ => out.push(ch),
        }
    }
    out
}

fn path_text(bytes: &[u8]) -> String {
    escape_bytes(bytes, false)
}

/// Bytes of the zero blocks that terminate an archive.
pub fn end_block() -> [u8; BLOCK] {
    [0u8; BLOCK]
}

/// Padding needed after a payload of `size` bytes.
pub const fn padding(size: u64) -> usize {
    let remainder = (size % BLOCK as u64) as usize;
    if remainder == 0 {
        0
    } else {
        BLOCK - remainder
    }
}

/// Split a full member path into ustar `prefix` and `name` fields.
///
/// The whole path is used as `name` when it fits there. Otherwise the leftmost
/// `/` that leaves a prefix of at most [`PREFIX_LEN`] bytes and a name of at
/// most [`NAME_LEN`] bytes is used, which makes the split a pure function of the
/// path.
pub fn split_name(full: &[u8]) -> Result<(&[u8], &[u8])> {
    if full.is_empty() {
        return Err(Error::data("member path is empty".to_string()));
    }
    if full.len() <= NAME_LEN {
        return Ok((&[], full));
    }
    for (index, byte) in full.iter().enumerate() {
        if *byte != b'/' || index == 0 || index > PREFIX_LEN {
            continue;
        }
        let name = &full[index + 1..];
        if name.is_empty() || name.len() > NAME_LEN {
            continue;
        }
        return Ok((&full[..index], name));
    }
    Err(Error::data(format!(
        "member path {:?} does not fit a ustar header: a {} byte prefix and a {} byte name are allowed",
        path_text(full),
        PREFIX_LEN,
        NAME_LEN
    )))
}

/// Bytes stored in `name` and `prefix` for an entry, directory separator
/// included.
fn header_path(path: &MemberPath, kind: EntryKind) -> Vec<u8> {
    let mut full = path.bytes().to_vec();
    if kind == EntryKind::Dir {
        full.push(b'/');
    }
    full
}

/// Check that `path` can be stored in a ustar header.
pub fn header_fits(path: &MemberPath, kind: EntryKind) -> Result<()> {
    split_name(&header_path(path, kind)).map(|_| ())
}

/// Write a zero padded octal field with a terminating NUL.
fn put_octal(field: &mut [u8], value: u64) -> Result<()> {
    let digits = field.len() - 1;
    let room = 8u64
        .checked_pow(digits as u32)
        .ok_or_else(|| Error::data("octal field width is out of range".to_string()))?;
    if value >= room {
        return Err(Error::data(format!(
            "header value {value} does not fit {digits} octal digits"
        )));
    }
    let text = format!("{value:0width$o}", width = digits);
    field[..digits].copy_from_slice(text.as_bytes());
    field[digits] = 0;
    Ok(())
}

/// Encode one deterministic ustar header block.
pub fn encode_header(path: &MemberPath, kind: EntryKind, size: u64) -> Result<[u8; BLOCK]> {
    let full = header_path(path, kind);
    let (prefix, name) = split_name(&full)?;

    let mut block = [0u8; BLOCK];
    block[..name.len()].copy_from_slice(name);
    put_octal(
        &mut block[MODE_RANGE],
        u64::from(match kind {
            EntryKind::File => FILE_MODE,
            EntryKind::Dir => DIR_MODE,
        }),
    )?;
    put_octal(&mut block[UID_RANGE], 0)?;
    put_octal(&mut block[GID_RANGE], 0)?;
    put_octal(&mut block[SIZE_RANGE], size)?;
    put_octal(&mut block[MTIME_RANGE], FIXED_MTIME)?;
    block[CHKSUM_RANGE].fill(b' ');
    block[TYPEFLAG] = kind.typeflag();
    block[MAGIC_RANGE].copy_from_slice(b"ustar\0");
    block[VERSION_RANGE].copy_from_slice(b"00");
    // Owner names stay empty and device numbers stay zero.
    put_octal(&mut block[DEVMAJOR_RANGE], 0)?;
    put_octal(&mut block[DEVMINOR_RANGE], 0)?;
    block[PREFIX_RANGE.start..PREFIX_RANGE.start + prefix.len()].copy_from_slice(prefix);
    let _ = (&UNAME_RANGE, &GNAME_RANGE);

    let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
    let text = format!("{sum:06o}\0 ");
    block[CHKSUM_RANGE].copy_from_slice(text.as_bytes());
    Ok(block)
}

/// A validated header read from an archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// Canonical relative path.
    pub path: MemberPath,
    /// Entry kind.
    pub kind: EntryKind,
    /// Permission bits, without the recorded file type and without setuid,
    /// setgid or sticky.
    pub mode: u32,
    /// Payload length in bytes, zero for a directory.
    pub size: u64,
}

/// Read one octal field.
fn parse_octal(field: &[u8], label: &str) -> Result<u64> {
    if field.first().is_some_and(|byte| byte & 0x80 != 0) {
        return Err(Error::data(format!(
            "header field {label} uses base-256 encoding, which is not supported"
        )));
    }
    let mut end = field.len();
    while end > 0 && (field[end - 1] == 0 || field[end - 1] == b' ') {
        end -= 1;
    }
    let mut start = 0;
    while start < end && field[start] == b' ' {
        start += 1;
    }
    if start == end {
        return Err(Error::data(format!("header field {label} is empty")));
    }
    let mut value: u64 = 0;
    for byte in &field[start..end] {
        if !(b'0'..=b'7').contains(byte) {
            return Err(Error::data(format!(
                "header field {label} is not an octal number"
            )));
        }
        value = value
            .checked_mul(8)
            .and_then(|value| value.checked_add(u64::from(byte - b'0')))
            .ok_or_else(|| Error::data(format!("header field {label} overflows")))?;
    }
    Ok(value)
}

/// Read an octal field that may be left empty, in which case it is zero.
fn parse_octal_or_zero(field: &[u8], label: &str) -> Result<u64> {
    if field.iter().all(|byte| *byte == 0 || *byte == b' ') {
        return Ok(0);
    }
    parse_octal(field, label)
}

/// Bytes of a NUL terminated fixed width field, without the terminator.
fn field_bytes<'a>(block: &'a [u8], range: std::ops::Range<usize>) -> &'a [u8] {
    let field = &block[range];
    match field.iter().position(|byte| *byte == 0) {
        Some(index) => &field[..index],
        None => field,
    }
}

fn checksum(block: &[u8]) -> u32 {
    let mut sum: u32 = 0;
    for (index, byte) in block.iter().enumerate() {
        let value = if CHKSUM_RANGE.contains(&index) {
            u32::from(b' ')
        } else {
            u32::from(*byte)
        };
        sum += value;
    }
    sum
}

/// Parse one block: `None` for the end-of-archive zero block, otherwise the
/// validated header.
pub fn parse_header(block: &[u8], limits: Limits) -> Result<Option<Header>> {
    if block.len() != BLOCK {
        return Err(Error::data(format!(
            "archive block is {} bytes, not {BLOCK}",
            block.len()
        )));
    }
    if block.iter().all(|byte| *byte == 0) {
        return Ok(None);
    }

    let declared = parse_octal(&block[CHKSUM_RANGE], "checksum")?;
    let computed = checksum(block);
    if declared != u64::from(computed) {
        return Err(Error::data(format!(
            "header checksum mismatch: declared {declared}, computed {computed}"
        )));
    }

    // The magic and version fields together say which ustar dialect a header
    // is: POSIX `"ustar\0" "00"` or GNU `"ustar " " \0"`, which is the
    // `b"ustar  \0"` run a GNU writer puts at bytes 257..265.
    let magic = &block[MAGIC_RANGE];
    let version = &block[VERSION_RANGE];
    let flavour = if magic == b"ustar\0" && version == b"00" {
        Flavour::Posix
    } else if magic == b"ustar " && version == b" \0" {
        Flavour::Gnu
    } else {
        return Err(Error::data(
            "header magic is not ustar: the magic and version fields are neither POSIX \"ustar\\0\" \"00\" nor GNU \"ustar \" \" \\0\""
                .to_string(),
        ));
    };

    let kind = match block[TYPEFLAG] {
        b'0' | 0 => EntryKind::File,
        b'5' => EntryKind::Dir,
        b'1' | b'2' => {
            return Err(Error::data(
                "entry is a link, and links are not supported".to_string(),
            ))
        }
        b'3' | b'4' | b'6' => {
            return Err(Error::data(
                "entry is a special file, and special files are not supported".to_string(),
            ))
        }
        b'L' | b'K' => {
            return Err(Error::data(
                "entry uses a GNU long-name extension, which is not supported".to_string(),
            ))
        }
        other => {
            return Err(Error::data(format!(
                "entry type {:?} is not supported",
                char::from(other)
            )))
        }
    };

    if !block[LINKNAME_RANGE].iter().all(|byte| *byte == 0) {
        return Err(Error::data(
            "entry carries a link name, and links are not supported".to_string(),
        ));
    }

    let mode = entry_mode(parse_octal(&block[MODE_RANGE], "mode")?, kind)?;
    parse_octal(&block[UID_RANGE], "uid")?;
    parse_octal(&block[GID_RANGE], "gid")?;
    parse_octal(&block[MTIME_RANGE], "mtime")?;
    // Device numbers are meaningless here: device entries are refused below, and
    // producers that leave these two fields empty are accepted as writing zero.
    parse_octal_or_zero(&block[DEVMAJOR_RANGE], "devmajor")?;
    parse_octal_or_zero(&block[DEVMINOR_RANGE], "devminor")?;
    let size = parse_octal(&block[SIZE_RANGE], "size")?;
    let _ = (UNAME_RANGE, GNAME_RANGE);

    let mut name = field_bytes(block, 0..NAME_LEN);
    // Only a POSIX header carries a prefix. A GNU header keeps its atime, ctime
    // and sparse extension fields in the same bytes, so reading them as a
    // prefix would invent a path the writer never named.
    let prefix: &[u8] = match flavour {
        Flavour::Posix => field_bytes(block, PREFIX_RANGE),
        Flavour::Gnu => &[],
    };
    match kind {
        EntryKind::Dir => {
            if name.last() == Some(&b'/') {
                name = &name[..name.len() - 1];
            }
            if size != 0 {
                return Err(Error::data(format!(
                    "directory entry {:?} declares a {size} byte payload",
                    path_text(name)
                )));
            }
        }
        EntryKind::File => {
            if name.last() == Some(&b'/') {
                return Err(Error::data(format!(
                    "regular file entry {:?} ends with a separator",
                    path_text(name)
                )));
            }
        }
    }
    if name.is_empty() {
        return Err(Error::data("header has an empty name".to_string()));
    }
    if !prefix.is_empty() {
        if prefix[0] == b'/' {
            return Err(Error::data(format!(
                "header prefix {:?} is absolute",
                path_text(prefix)
            )));
        }
        if prefix[prefix.len() - 1] == b'/' {
            return Err(Error::data(format!(
                "header prefix {:?} ends with a separator",
                path_text(prefix)
            )));
        }
    }
    let mut joined = Vec::with_capacity(prefix.len() + 1 + name.len());
    if !prefix.is_empty() {
        joined.extend_from_slice(prefix);
        joined.push(b'/');
    }
    joined.extend_from_slice(name);
    let path = MemberPath::parse(&joined)?;

    if kind == EntryKind::File && size > limits.raw_entry() as u64 {
        return Err(Error::data(format!(
            "file entry {:?} is {size} bytes, larger than the {} byte file entry budget",
            path.text(),
            limits.raw_entry()
        )));
    }

    Ok(Some(Header {
        path,
        kind,
        mode,
        size,
    }))
}

/// Which ustar dialect a header is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flavour {
    /// POSIX ustar: magic `"ustar\0"`, version `"00"`, and a `prefix` field.
    Posix,
    /// GNU tar: magic `"ustar "`, version `" \0"`, no `prefix` field, and
    /// extension fields where a POSIX header keeps the prefix.
    Gnu,
}

/// Normalise the header's mode field to the permission bits it may carry.
///
/// GNU tar records the file type in the same field — `040775` for a directory,
/// `0100644` for a regular file — so type bits that match the entry's own kind
/// are accepted and removed rather than refused as out of range. Type bits that
/// disagree with the entry kind are refused, and setuid, setgid and sticky are
/// dropped, so an extracted entry can never gain a privilege bit it was not
/// meant to have.
fn entry_mode(raw: u64, kind: EntryKind) -> Result<u32> {
    let recorded = raw & 0o170000;
    let expected = match kind {
        EntryKind::File => 0o100000,
        EntryKind::Dir => 0o040000,
    };
    if recorded != 0 && recorded != expected {
        return Err(Error::data(format!(
            "header mode {raw:o} records file type bits that do not match a {}",
            kind.label()
        )));
    }
    Ok((raw & 0o0777) as u32)
}

/// One payload location inside a validated archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Entry kind.
    pub kind: EntryKind,
    /// Canonical relative path.
    pub path: MemberPath,
    /// Permission bits from the header, without its file type and without
    /// setuid, setgid or sticky.
    pub mode: u32,
    /// Offset of the payload inside the archive buffer.
    pub offset: usize,
    /// Payload length in bytes.
    pub size: u64,
}

/// Parse an archive into its ordered manifest.
///
/// The whole archive is validated before anything is returned: every block
/// boundary, payload, padding run and end record is checked, every path is
/// canonicalised and checked against the depth, component and count budgets,
/// and the kind of every path — including the directories implied by a child
/// path — is made consistent. Callers can therefore act on the result without
/// learning anything new from the filesystem.
pub fn read_manifest(bytes: &[u8], limits: Limits) -> Result<Vec<Entry>> {
    if bytes.len() > limits.archive() {
        return Err(Error::data(format!(
            "archive is {} bytes, larger than the {} byte archive budget",
            bytes.len(),
            limits.archive()
        )));
    }
    if bytes.len() % BLOCK != 0 {
        return Err(Error::data(format!(
            "archive is {} bytes, not a whole number of {BLOCK} byte blocks",
            bytes.len()
        )));
    }

    let mut entries: Vec<Entry> = Vec::new();
    let mut offset = 0usize;
    let mut terminated = false;

    while offset < bytes.len() {
        let header = parse_header(&bytes[offset..offset + BLOCK], limits)?;
        let next = match header {
            None => {
                // The end-of-archive marker ends the entries; everything after
                // it must be zero padding.
                terminated = true;
                offset += BLOCK;
                break;
            }
            Some(header) => {
                let size = usize::try_from(header.size).map_err(|_| {
                    Error::data(format!(
                        "entry {:?} declares a payload this platform cannot address",
                        header.path.text()
                    ))
                })?;
                let start = offset
                    .checked_add(BLOCK)
                    .ok_or_else(|| Error::data("archive offset overflows".to_string()))?;
                let end = start
                    .checked_add(size)
                    .ok_or_else(|| Error::data("entry payload end overflows".to_string()))?;
                if end > bytes.len() {
                    return Err(Error::data(format!(
                        "archive is truncated: entry {:?} needs bytes up to {end}, but the archive is {} bytes",
                        header.path.text(),
                        bytes.len()
                    )));
                }
                let padded = start
                    .checked_add(size)
                    .and_then(|value| value.checked_add(padding(header.size)))
                    .ok_or_else(|| Error::data("entry padding end overflows".to_string()))?;
                if padded > bytes.len() {
                    return Err(Error::data(format!(
                        "archive is truncated: entry {:?} needs bytes up to {padded}, but the archive is {} bytes",
                        header.path.text(),
                        bytes.len()
                    )));
                }
                if bytes[end..padded].iter().any(|byte| *byte != 0) {
                    return Err(Error::data(format!(
                        "padding after entry {:?} is not zero",
                        header.path.text()
                    )));
                }
                if entries.len() == MAX_ENTRIES {
                    return Err(Error::data(format!(
                        "archive has more than {MAX_ENTRIES} entries"
                    )));
                }
                entries.push(Entry {
                    kind: header.kind,
                    path: header.path,
                    mode: header.mode,
                    offset: start,
                    size: header.size,
                });
                padded
            }
        };
        offset = next;
    }

    if !terminated {
        return Err(Error::data(
            "archive is truncated: it has no end-of-archive marker".to_string(),
        ));
    }
    if bytes[offset..].iter().any(|byte| *byte != 0) {
        return Err(Error::data(
            "archive has non-zero bytes after the end-of-archive marker".to_string(),
        ));
    }

    validate_manifest(&entries)?;
    Ok(entries)
}

/// Check that the manifest is consistent and inside the structural budgets.
///
/// Every path is inserted with its kind; the ancestors of a path are implied
/// directories. A path may be a file or a directory but not both, and a path
/// may appear once, except that a directory implied by a child may later be
/// declared explicitly. The number of distinct paths, implied directories
/// included, is capped at [`MAX_ENTRIES`].
fn validate_manifest(entries: &[Entry]) -> Result<()> {
    let mut kinds: BTreeMap<&[u8], (EntryKind, bool)> = BTreeMap::new();

    for entry in entries {
        let bytes = entry.path.bytes();
        let mut start = 0usize;
        while let Some(found) = bytes[start..].iter().position(|byte| *byte == b'/') {
            let prefix = &bytes[..start + found];
            start += found + 1;
            match kinds.get(prefix) {
                Some((EntryKind::File, _)) => {
                    return Err(Error::data(format!(
                        "entry {:?} is a file but {:?} is below it",
                        path_text(prefix),
                        entry.path.text()
                    )))
                }
                Some(_) => {}
                None => {
                    if kinds.len() == MAX_ENTRIES {
                        return Err(Error::data(format!(
                            "archive has more than {MAX_ENTRIES} entries and implied directories"
                        )));
                    }
                    kinds.insert(prefix, (EntryKind::Dir, false));
                }
            }
        }

        match kinds.get_mut(bytes) {
            Some((kind, explicit)) => {
                if *kind != entry.kind {
                    return Err(Error::data(format!(
                        "path {:?} is both a {} and a {}",
                        entry.path.text(),
                        kind.label(),
                        entry.kind.label()
                    )));
                }
                if *explicit {
                    return Err(Error::data(format!(
                        "path {:?} appears more than once",
                        entry.path.text()
                    )));
                }
                *explicit = true;
            }
            None => {
                if kinds.len() == MAX_ENTRIES {
                    return Err(Error::data(format!(
                        "archive has more than {MAX_ENTRIES} entries and implied directories"
                    )));
                }
                kinds.insert(bytes, (entry.kind, true));
            }
        }
    }
    Ok(())
}
