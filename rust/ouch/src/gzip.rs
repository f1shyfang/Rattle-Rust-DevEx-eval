//! Deterministic single-member gzip framing (RFC 1952) over the stage 1 raw
//! DEFLATE codec.
//!
//! Only the framing lives here: the compressed payload is produced and consumed
//! by [`crate::codec`], which is unchanged. This module owns the ten byte header,
//! the optional header fields, the eight byte trailer, and with them the CRC32
//! and ISIZE checks the format requires.
//!
//! # Written form
//!
//! [`encode`] emits exactly one member, byte for byte reproducible from its two
//! inputs, the payload and an optional metadata name:
//!
//! | field | value |
//! | --- | --- |
//! | `ID1` `ID2` | `1f 8b` |
//! | `CM` | `8` (deflate) |
//! | `FLG` | `0x08` when a name is given, `0x00` otherwise |
//! | `MTIME` | `0` — no timestamp, so the output does not depend on the clock |
//! | `XFL` | `0` — no level hint |
//! | `OS` | `255` — unknown, so the output does not depend on the platform |
//! | `FNAME` | the metadata name, NUL terminated, when one is given |
//! | trailer | CRC32 of the payload, then ISIZE, both little endian |
//!
//! `FEXTRA`, `FCOMMENT` and `FHCRC` are never written. `ISIZE` is the payload
//! length modulo 2^32, which is exact because a payload is bounded by
//! [`PayloadBound::budget`], far below that modulus.
//!
//! # Read form
//!
//! [`decode`] accepts one member and nothing else:
//!
//! * the magic, `CM == 8` and the reserved `FLG` bits are checked;
//! * all of the optional fields share one [`METADATA_BUDGET`] of 64 KiB: the
//!   `XLEN` and payload of `FEXTRA`, the bytes and NUL terminator of `FNAME` and
//!   `FCOMMENT`, and the two bytes of `FHCRC` are charged to it, so no
//!   combination of optional fields can exceed one bounded amount of metadata;
//! * `FEXTRA` is length prefixed and read only after its `XLEN` fits the input;
//!   `FNAME` and `FCOMMENT` are refused when unterminated;
//! * `FHCRC`, when present, must equal the low 16 bits of the CRC32 of the
//!   header bytes that precede it;
//! * the deflate span is taken from the codec's exact consumed count, so the
//!   trailer is located at a checked offset rather than at the end of the file;
//! * the trailer must be exactly eight bytes and must match the decoded bytes:
//!   a CRC32 mismatch, an `ISIZE` mismatch, a short trailer and any surplus byte
//!   after the trailer are refused.
//!
//! A second member after the first is refused rather than concatenated, so a
//! file either holds exactly one member or is a data refusal.
//!
//! `MTIME`, `XFL`, `OS` and `FNAME` are metadata. They are parsed, bounded and
//! reported in [`Header`], and nothing else in this crate is derived from them:
//! member names, extraction targets and listing output come from the operand
//! name and the archive contents.
//!
//! # Bounds
//!
//! A member decodes to at most [`PayloadBound::budget`] bytes: the raw entry
//! budget (32 MiB by default) for a member that holds one file, and the archive
//! budget (64 MiB by default) for one that holds a tar. The member itself, in
//! either direction, is a raw payload: reading one allocates at most the encoded
//! input inside the raw budget plus the decoded payload inside the bound it was
//! given, and the bytes [`encode`] produces are checked against the raw budget
//! before they are returned, so a member that could not be read back is refused
//! rather than written. Encoding charges the payload to that same bound and the
//! encoded stream to the raw entry budget, so a tar may be larger than one file
//! while the member carrying it stays a raw payload.
//!
//! The optional header fields are bounded separately, by one
//! [`METADATA_BUDGET`] of 64 KiB shared by all of them. The name this crate
//! generates is bounded by [`MAX_FNAME`], which is a writer's bound and not an
//! input budget: a member read here may carry a name wider than this crate would
//! ever write, and one written here always fits inside what it reads.

use crate::codec;
use crate::error::{Error, Result};
use crate::limits::{ByteBudget, Limits};

/// First identification byte.
pub const ID1: u8 = 0x1f;
/// Second identification byte.
pub const ID2: u8 = 0x8b;
/// The two identification bytes of a gzip member.
pub const MAGIC: [u8; 2] = [ID1, ID2];

/// The only accepted compression method: deflate.
pub const CM_DEFLATE: u8 = 8;

/// Header CRC16 present.
pub const FLAG_FHCRC: u8 = 1 << 1;
/// Extra field present.
pub const FLAG_FEXTRA: u8 = 1 << 2;
/// Original file name present.
pub const FLAG_FNAME: u8 = 1 << 3;
/// Comment present.
pub const FLAG_FCOMMENT: u8 = 1 << 4;
/// Bits that must be zero in `FLG`.
pub const FLAG_RESERVED: u8 = 0b1110_0000;

/// Modification time written for every member.
pub const FIXED_MTIME: u32 = 0;
/// Extra flags written for every member.
pub const FIXED_XFL: u8 = 0;
/// Operating system written for every member: unknown.
pub const FIXED_OS: u8 = 255;

/// Width of the fixed header, up to and including `OS`.
pub const FIXED_HEADER_LEN: usize = 10;
/// Width of the trailer: CRC32 and ISIZE.
pub const TRAILER_LEN: usize = 8;

/// Longest `FNAME` this crate writes: the generated-name bound.
///
/// It is deliberately separate from [`METADATA_BUDGET`], which is what the
/// reader charges. Every name this crate generates fits it, and a member written
/// here is narrower than the read budget, which is what keeps the two numbers
/// from being confused: the reader accepts more metadata than this crate
/// generates, and generates far less than it accepts.
pub const MAX_FNAME: usize = 255;

/// One aggregate budget for the optional header fields of an input member.
///
/// `FEXTRA` (its `XLEN` and its payload), `FNAME` and `FCOMMENT` (their bytes and
/// their NUL terminator) and `FHCRC` (its two bytes) are all charged to this
/// single budget, so no combination of optional fields can make the reader
/// accept more metadata than this, and no per-field ceiling is needed.
pub const METADATA_BUDGET: usize = 64 * 1024;

/// Widest header this crate writes: fixed fields, `FNAME` and its NUL.
pub const MAX_HEADER: usize = FIXED_HEADER_LEN + MAX_FNAME + 1;
/// Bytes a member adds around a payload within its budget: the widest header,
/// its NUL, and the trailer.
pub const MAX_OVERHEAD: usize = MAX_HEADER + TRAILER_LEN;

const CRC32_POLYNOMIAL: u32 = 0xedb8_8320;

/// The gzip CRC32 as RFC 1952 defines it: reflected, initial value all ones,
/// final complement, over the uncompressed bytes.
const CRC32_TABLE: [u32; 256] = crc32_table();

const fn crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0usize;
    while index < 256 {
        let mut crc = index as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                CRC32_POLYNOMIAL ^ (crc >> 1)
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
}

/// CRC32 of `bytes`.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        let index = ((crc ^ u32::from(*byte)) & 0xff) as usize;
        crc = CRC32_TABLE[index] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

/// Which budget a member's payload is charged to.
///
/// A standalone member holds one regular file, so its payload is a raw entry. A
/// member that carries a tar holds an archive, so its payload may reach the
/// larger archive budget. The member itself is always what is written to disk
/// or read from it, and is a raw payload in either direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadBound {
    /// The raw entry budget: one file, in either direction.
    RawEntry,
    /// The archive budget: the decoded or generated bytes of a tar.
    Archive,
}

impl PayloadBound {
    /// The check-only budget this bound names.
    pub const fn budget(self, limits: Limits) -> ByteBudget {
        match self {
            Self::RawEntry => limits.raw_entry_budget(),
            Self::Archive => limits.archive_budget(),
        }
    }
}

/// What the header of a member says about it.
///
/// These are metadata: they are bounded and reported, and never used to name or
/// place anything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    /// Modification time in seconds, `0` for none.
    pub mtime: u32,
    /// Extra flags.
    pub xfl: u8,
    /// Operating system code.
    pub os: u8,
    /// `FEXTRA` payload.
    pub extra: Option<Vec<u8>>,
    /// `FNAME` payload, without its NUL.
    pub name: Option<Vec<u8>>,
    /// `FCOMMENT` payload, without its NUL.
    pub comment: Option<Vec<u8>>,
    /// `FHCRC` payload, verified against the header bytes before it.
    pub header_crc: Option<u16>,
}

/// One decoded member: its header metadata and its payload.
#[derive(Debug)]
pub struct Member {
    header: Header,
    bytes: Vec<u8>,
}

impl Member {
    pub fn header(&self) -> &Header {
        &self.header
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

/// A bounded forward cursor over the member bytes.
struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.at)
    }

    /// Take the next `count` bytes, checking the bound before reading.
    fn take(&mut self, count: usize, label: &str) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(count)
            .ok_or_else(|| Error::data(format!("gzip header offset overflows at {label}")))?;
        if end > self.bytes.len() {
            return Err(Error::data(format!(
                "gzip header is truncated: {label} needs {count} bytes, but {} remain",
                self.remaining()
            )));
        }
        let slice = &self.bytes[self.at..end];
        self.at = end;
        Ok(slice)
    }

    fn byte(&mut self, label: &str) -> Result<u8> {
        Ok(self.take(1, label)?[0])
    }

    fn u16_le(&mut self, label: &str) -> Result<u16> {
        let bytes = self.take(2, label)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    /// Read a NUL terminated field, charging its bytes and its terminator to the
    /// metadata budget before they are consumed.
    fn text(&mut self, label: &str, metadata: &mut ByteBudget) -> Result<&'a [u8]> {
        // The terminator has to fit too, so the text may be at most one byte
        // shorter than what the budget still allows.
        let room = metadata.remaining().saturating_sub(1);
        let available = self.remaining();
        let window = available.min(room + 1);
        let found = self.bytes[self.at..self.at + window]
            .iter()
            .position(|byte| *byte == 0);
        match found {
            Some(offset) => {
                metadata.charge(offset + 1)?;
                let field = &self.bytes[self.at..self.at + offset];
                self.at += offset + 1;
                Ok(field)
            }
            None if available > room => Err(Error::data(format!(
                "gzip header {label} does not fit the {METADATA_BUDGET} byte metadata budget: {room} bytes are left"
            ))),
            None => Err(Error::data(format!(
                "gzip header {label} is not NUL terminated"
            ))),
        }
    }
}

/// Encode the deterministic header of one member.
///
/// `name` is written as `FNAME` metadata. It must be one path component: at most
/// [`MAX_FNAME`] bytes, not empty and free of NUL bytes. Callers in this crate
/// pass a leaf that the canonical basename policy already accepted.
pub fn encode_header(name: Option<&[u8]>) -> Result<Vec<u8>> {
    if let Some(bytes) = name {
        if bytes.is_empty() {
            return Err(Error::data(
                "gzip member name is empty, so it cannot be metadata".to_string(),
            ));
        }
        if bytes.len() > MAX_FNAME {
            return Err(Error::data(format!(
                "gzip member name is {} bytes, longer than the {MAX_FNAME} byte field",
                bytes.len()
            )));
        }
        if bytes.contains(&0) {
            return Err(Error::data(
                "gzip member name contains a NUL byte".to_string(),
            ));
        }
    }

    let mut header = Vec::with_capacity(FIXED_HEADER_LEN + name.map_or(0, |n| n.len() + 1));
    header.push(ID1);
    header.push(ID2);
    header.push(CM_DEFLATE);
    header.push(if name.is_some() { FLAG_FNAME } else { 0 });
    header.extend_from_slice(&FIXED_MTIME.to_le_bytes());
    header.push(FIXED_XFL);
    header.push(FIXED_OS);
    if let Some(bytes) = name {
        header.extend_from_slice(bytes);
        header.push(0);
    }
    Ok(header)
}

/// The eight trailer bytes for `payload`: CRC32 then ISIZE, little endian.
pub fn encode_trailer(payload: &[u8]) -> [u8; TRAILER_LEN] {
    let mut trailer = [0u8; TRAILER_LEN];
    trailer[0..4].copy_from_slice(&crc32(payload).to_le_bytes());
    let isize = (payload.len() as u64 & 0xffff_ffff) as u32;
    trailer[4..8].copy_from_slice(&isize.to_le_bytes());
    trailer
}

/// Frame `payload` as one deterministic member.
///
/// The payload is checked against `bound` before a buffer grows, the encoded
/// stream is charged to the raw entry budget, and the member as a whole — what
/// a caller writes to disk — is bounded by the raw entry budget too.
pub fn encode(
    payload: &[u8],
    name: Option<&[u8]>,
    limits: Limits,
    bound: PayloadBound,
) -> Result<Vec<u8>> {
    bound.budget(limits).check_len(payload.len())?;
    let header = encode_header(name)?;
    let encoded =
        codec::deflate_raw_bounded(payload, bound.budget(limits), limits.raw_entry_budget())?;
    let trailer = encode_trailer(payload);

    let written = limits.raw_entry_budget();
    let mut member: Vec<u8> = Vec::new();
    for part in [header.as_slice(), encoded.as_slice(), trailer.as_slice()] {
        crate::limits::append_bounded(&mut member, &written, part)?;
    }
    Ok(member)
}

/// Parse the header of one member, returning it and the offset where its deflate
/// stream starts.
///
/// Every read is bounded by the input length and by [`METADATA_BUDGET`], which
/// all of the optional fields share; a truncation, an unterminated text field, a
/// reserved flag bit, a foreign compression method or a mismatched `FHCRC` is a
/// data refusal.
pub fn parse_header(input: &[u8]) -> Result<(Header, usize)> {
    let mut cursor = Cursor::new(input);
    let mut metadata = ByteBudget::new("gzip header metadata", METADATA_BUDGET);

    let magic = cursor.take(2, "identification bytes")?;
    if magic != MAGIC {
        return Err(Error::data(format!(
            "not a gzip member: identification bytes are {:02x} {:02x}, not 1f 8b",
            magic[0], magic[1]
        )));
    }
    let method = cursor.byte("compression method")?;
    if method != CM_DEFLATE {
        return Err(Error::data(format!(
            "gzip compression method {method} is not deflate (8)"
        )));
    }
    let flags = cursor.byte("flags")?;
    if flags & FLAG_RESERVED != 0 {
        return Err(Error::data(format!(
            "gzip header flags {flags:#04x} use reserved bits, which must be zero"
        )));
    }

    let mut header = Header::default();
    let mtime = cursor.take(4, "modification time")?;
    header.mtime = u32::from_le_bytes([mtime[0], mtime[1], mtime[2], mtime[3]]);
    header.xfl = cursor.byte("extra flags")?;
    header.os = cursor.byte("operating system")?;

    if flags & FLAG_FEXTRA != 0 {
        let len = usize::from(cursor.u16_le("extra field length")?);
        // The length bytes and the field are charged to the same budget.
        metadata.charge(2 + len)?;
        header.extra = Some(cursor.take(len, "extra field")?.to_vec());
    }
    if flags & FLAG_FNAME != 0 {
        header.name = Some(cursor.text("name", &mut metadata)?.to_vec());
    }
    if flags & FLAG_FCOMMENT != 0 {
        header.comment = Some(cursor.text("comment", &mut metadata)?.to_vec());
    }
    if flags & FLAG_FHCRC != 0 {
        metadata.charge(2)?;
        let computed = (crc32(&input[..cursor.at]) & 0xffff) as u16;
        let stored = cursor.u16_le("header CRC16")?;
        if stored != computed {
            return Err(Error::data(format!(
                "gzip header CRC16 mismatch: declared {stored:#06x}, computed {computed:#06x}"
            )));
        }
        header.header_crc = Some(stored);
    }

    Ok((header, cursor.at))
}

/// Decode exactly one member from `input`.
///
/// The member bytes are bounded as a raw payload, its decoded payload by
/// `bound`; the trailer is located from the codec's exact consumed count, must
/// be eight bytes long, must match the payload's CRC32 and ISIZE, and must be
/// the end of the input. Surplus bytes and a second member are refused.
pub fn decode(input: &[u8], limits: Limits, bound: PayloadBound) -> Result<Member> {
    limits.raw_entry_budget().check_len(input.len())?;
    let (header, start) = parse_header(input)?;
    let inflated = codec::inflate_raw_bounded(&input[start..], bound.budget(limits))?;

    let trailer_at = start
        .checked_add(inflated.consumed())
        .ok_or_else(|| Error::data("gzip member offset overflows".to_string()))?;
    let rest = input.get(trailer_at..).ok_or_else(|| {
        Error::data(format!(
            "gzip member is truncated: its deflate stream reaches byte {trailer_at} of {}",
            input.len()
        ))
    })?;
    if rest.len() < TRAILER_LEN {
        return Err(Error::data(format!(
            "gzip member is truncated: {} trailer bytes present, {TRAILER_LEN} needed",
            rest.len()
        )));
    }
    let (trailer, surplus) = rest.split_at(TRAILER_LEN);
    if !surplus.is_empty() {
        if surplus.starts_with(&MAGIC) {
            return Err(Error::data(
                "only a single gzip member is supported, and this input holds another member"
                    .to_string(),
            ));
        }
        return Err(Error::data(format!(
            "trailing data after the gzip member: {} bytes after its trailer",
            surplus.len()
        )));
    }

    let bytes = inflated.into_bytes();
    let declared_crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let computed_crc = crc32(&bytes);
    if declared_crc != computed_crc {
        return Err(Error::data(format!(
            "gzip CRC32 mismatch: declared {declared_crc:#010x}, computed {computed_crc:#010x}"
        )));
    }
    let declared_size = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
    let computed_size = (bytes.len() as u64 & 0xffff_ffff) as u32;
    if declared_size != computed_size {
        return Err(Error::data(format!(
            "gzip ISIZE mismatch: declared {declared_size} bytes, decoded {computed_size}"
        )));
    }

    Ok(Member { header, bytes })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An independent bit-at-a-time CRC32, used to cross-check the table.
    fn bitwise_crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    CRC32_POLYNOMIAL ^ (crc >> 1)
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn sample(len: usize) -> Vec<u8> {
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        (0..len)
            .map(|index| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                if index < 256 {
                    index as u8
                } else {
                    (state >> 33) as u8
                }
            })
            .collect()
    }

    #[test]
    fn crc32_matches_the_published_check_values() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b"a"), 0xe8b7_be43);
    }

    #[test]
    fn table_crc32_agrees_with_a_bit_at_a_time_crc32() {
        for len in [0usize, 1, 2, 7, 64, 255, 256, 1000, 4096] {
            let bytes = sample(len);
            assert_eq!(crc32(&bytes), bitwise_crc32(&bytes), "length {len}");
        }
    }

    #[test]
    fn decoded_payload_is_bounded_by_the_raw_entry_budget() {
        let limits = Limits::new(64, 1024 * 1024);
        let error = encode(&[0u8; 65], None, limits, PayloadBound::RawEntry)
            .expect_err("payload above the budget");
        assert!(error.to_string().contains("raw entry budget exceeded"));
    }

    #[test]
    fn names_are_validated_before_they_become_metadata() {
        assert!(encode_header(Some(b"")).is_err());
        assert!(encode_header(Some(&[b'a'; MAX_FNAME + 1])).is_err());
        assert!(encode_header(Some(b"nul\0byte")).is_err());
        assert!(encode_header(Some(&[b'a'; MAX_FNAME])).is_ok());
        assert_eq!(encode_header(None).unwrap().len(), FIXED_HEADER_LEN);
    }

    /// The optional fields share one budget: a name and a comment that each fit
    /// it alone are refused once their bytes, terminators included, pass it.
    #[test]
    fn the_optional_fields_share_one_metadata_budget() {
        let half = METADATA_BUDGET / 2;
        let mut header = vec![
            ID1,
            ID2,
            CM_DEFLATE,
            FLAG_FNAME | FLAG_FCOMMENT,
            0,
            0,
            0,
            0,
            0,
            FIXED_OS,
        ];
        header.extend(std::iter::repeat(b'a').take(half));
        header.push(0);
        header.extend(std::iter::repeat(b'b').take(half));
        header.push(0);

        let error = parse_header(&header).expect_err("the fields together exceed the budget");
        assert!(error.to_string().contains("metadata budget"), "{error}");
    }

    /// What the reader accepts and what the writer generates are separate
    /// bounds: a name wider than [`MAX_FNAME`] is read as metadata, and never
    /// written.
    #[test]
    fn the_read_budget_is_separate_from_the_generated_name_bound() {
        let name = vec![b'n'; MAX_FNAME * 3];
        let mut header = vec![ID1, ID2, CM_DEFLATE, FLAG_FNAME, 0, 0, 0, 0, 0, FIXED_OS];
        header.extend_from_slice(&name);
        header.push(0);

        let (parsed, at) = parse_header(&header).expect("a name wider than the generated bound");
        assert_eq!(parsed.name.as_deref(), Some(&name[..]));
        assert_eq!(at, header.len());
        assert!(
            encode_header(Some(&name)).is_err(),
            "the writer never generates that wide"
        );
    }

    /// Decode a member whose header and trailer were written by hand, so the
    /// trailer fields are checked against a published CRC32 value rather than
    /// against this crate's own encoder.
    #[test]
    fn decodes_a_hand_written_member_against_a_published_crc32() {
        let payload = b"123456789";
        let encoded = codec::deflate_raw(payload, Limits::default()).expect("deflate the payload");

        let mut member = vec![ID1, ID2, CM_DEFLATE, 0, 0, 0, 0, 0, 0, FIXED_OS];
        member.extend_from_slice(&encoded);
        member.extend_from_slice(&0xcbf4_3926u32.to_le_bytes());
        member.extend_from_slice(&(payload.len() as u32).to_le_bytes());

        let decoded =
            decode(&member, Limits::default(), PayloadBound::RawEntry).expect("decode the member");
        assert_eq!(decoded.bytes(), &payload[..]);
        assert_eq!(decoded.header().mtime, 0);
        assert_eq!(decoded.header().os, FIXED_OS);
        assert!(decoded.header().name.is_none());

        // The same payload framed here carries the same trailer, so the published
        // check value, the hand written trailer and the encoder agree.
        assert_eq!(
            &member[member.len() - TRAILER_LEN..],
            &encode_trailer(payload)[..]
        );
    }
}
