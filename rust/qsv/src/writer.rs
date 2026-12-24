//! Byte-oriented streaming CSV writer.
//!
//! Records are encoded canonically: comma-separated fields terminated by a single
//! LF, whatever delimiter the input used. A field is quoted when it holds a comma,
//! a quote, CR or LF, when it is the only field of its record and empty (a lone
//! empty field would otherwise read back as a blank line, which the reader skips),
//! and when it is the first field of the first record and starts with the UTF-8 BOM,
//! which quoting protects from the reader's stream prefix stripping. Quotes inside a
//! quoted field are doubled.
//!
//! # Size accounting
//!
//! The encoded size of a record is one byte per field content byte, one extra byte
//! per embedded quote, two bytes for each quoted field, one comma per field boundary,
//! and one for the terminating LF. The total, LF included, is accumulated with
//! checked arithmetic before anything is allocated, and a record past
//! [`MAX_ENCODED_RECORD_BYTES`] (32 MiB) is rejected, so the encode buffer never grows
//! past the largest accepted record and is reused between records. Write and flush
//! failures surface as [`Error::Io`].

use std::fmt;
use std::io::{self, Write};

use crate::reader::{BOM, DEFAULT_DELIMITER};

/// Encoded bytes allowed in one written record, LF included.
pub const MAX_ENCODED_RECORD_BYTES: usize = 32 * 1024 * 1024;

/// Error produced while writing records.
#[derive(Debug)]
pub enum Error {
    /// The underlying stream failed.
    Io(io::Error),
    /// A record with no fields cannot be represented as CSV.
    EmptyRecord,
    /// One record's encoded form grew past the size quota.
    RecordTooLarge { limit: usize },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(err) => write!(f, "Failed to write standard output: {err}"),
            Error::EmptyRecord => write!(f, "a record must hold at least one field"),
            Error::RecordTooLarge { limit } => {
                write!(f, "CSV error: a rendered record is longer than {limit} bytes")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Error::Io(err)
    }
}

/// Whether a field has to be quoted to read back as the same bytes.
fn needs_quotes(field: &[u8], lone_empty: bool, protect_bom: bool) -> bool {
    if lone_empty {
        return true;
    }
    if protect_bom && field.starts_with(&BOM) {
        return true;
    }
    field.iter().any(|byte| {
        *byte == DEFAULT_DELIMITER || *byte == b'"' || *byte == b'\r' || *byte == b'\n'
    })
}

/// Adds `extra` to `total`, rejecting the record once it passes `limit`.
fn grow(total: usize, extra: usize, limit: usize) -> Result<usize, Error> {
    match total.checked_add(extra) {
        Some(next) if next <= limit => Ok(next),
        _ => Err(Error::RecordTooLarge { limit }),
    }
}

/// Streaming writer that turns field bytes into canonical CSV.
pub struct CsvWriter<W: Write> {
    inner: W,
    max_record_bytes: usize,
    /// Encoded record under construction, reused between records.
    scratch: Vec<u8>,
    /// Records written so far.
    records: u64,
}

impl<W: Write> CsvWriter<W> {
    pub fn new(inner: W) -> Self {
        Self {
            inner,
            max_record_bytes: MAX_ENCODED_RECORD_BYTES,
            scratch: Vec::new(),
            records: 0,
        }
    }

    /// Lowers the record size limit, for quota checks.
    #[allow(dead_code)]
    pub fn with_max_record_bytes(mut self, max_record_bytes: usize) -> Self {
        self.max_record_bytes = max_record_bytes;
        self
    }

    /// Encodes one record from an iterator of field byte slices.
    ///
    /// The iterator is walked twice, once to size the record and once to encode it,
    /// so it has to be cheap to clone.
    pub fn write_fields<'a, I>(&mut self, fields: I) -> Result<(), Error>
    where
        I: IntoIterator<Item = &'a [u8]> + Clone,
    {
        let total = self.encoded_len(fields.clone())?;
        self.scratch.clear();
        self.scratch.reserve(total);
        let count = fields.clone().into_iter().count();
        for (index, field) in fields.into_iter().enumerate() {
            if index > 0 {
                self.scratch.push(DEFAULT_DELIMITER);
            }
            let lone_empty = count == 1 && field.is_empty();
            let protect_bom = self.records == 0 && index == 0;
            if needs_quotes(field, lone_empty, protect_bom) {
                self.scratch.push(b'"');
                for byte in field {
                    if *byte == b'"' {
                        self.scratch.push(b'"');
                    }
                    self.scratch.push(*byte);
                }
                self.scratch.push(b'"');
            } else {
                self.scratch.extend_from_slice(field);
            }
        }
        self.scratch.push(b'\n');
        self.inner.write_all(&self.scratch)?;
        self.records += 1;
        Ok(())
    }

    /// Flushes the underlying writer.
    pub fn flush(&mut self) -> Result<(), Error> {
        self.inner.flush()?;
        Ok(())
    }

    /// Size of the record once encoded, checked against the quota as it builds.
    fn encoded_len<'a, I>(&self, fields: I) -> Result<usize, Error>
    where
        I: IntoIterator<Item = &'a [u8]> + Clone,
    {
        let limit = self.max_record_bytes;
        let count = fields.clone().into_iter().count();
        if count == 0 {
            return Err(Error::EmptyRecord);
        }
        let mut total = 0usize;
        for (index, field) in fields.into_iter().enumerate() {
            let lone_empty = count == 1 && field.is_empty();
            let protect_bom = self.records == 0 && index == 0;
            let mut len = field.len();
            if needs_quotes(field, lone_empty, protect_bom) {
                len = grow(len, 2, limit)?;
                for byte in field {
                    if *byte == b'"' {
                        len = grow(len, 1, limit)?;
                    }
                }
            }
            if index > 0 {
                len = grow(len, 1, limit)?;
            }
            total = grow(total, len, limit)?;
        }
        grow(total, 1, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::{CsvWriter, Error};
    use crate::reader::{CsvReader, Fields, RecordReader};
    use std::io::Cursor;

    fn encode(fields: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut writer = CsvWriter::new(&mut out);
            writer.write_fields(fields.iter().copied()).expect("write succeeds");
            writer.flush().expect("flush succeeds");
        }
        out
    }

    #[test]
    fn writes_plain_fields_without_quotes() {
        assert_eq!(
            encode(&[&b"plain"[..], &b"b"[..]]),
            b"plain,b\n".to_vec()
        );
        assert_eq!(encode(&[&b" spaced "[..]]), b" spaced \n".to_vec());
        assert_eq!(encode(&[&b"a"[..], &b""[..]]), b"a,\n".to_vec());
    }

    #[test]
    fn quotes_only_when_the_field_needs_it() {
        assert_eq!(
            encode(&[&b"with,comma"[..]]),
            b"\"with,comma\"\n".to_vec()
        );
        assert_eq!(
            encode(&[&b"with\x22quote"[..]]),
            b"\x22with\x22\x22quote\x22\n".to_vec()
        );
        assert_eq!(
            encode(&[&b"line\nbreak"[..]]),
            b"\"line\nbreak\"\n".to_vec()
        );
        assert_eq!(
            encode(&[&b"cr\rbreak"[..]]),
            b"\"cr\rbreak\"\n".to_vec()
        );
    }

    #[test]
    fn quotes_a_lone_empty_field() {
        assert_eq!(encode(&[&b""[..]]), b"\x22\x22\n".to_vec());
        assert_eq!(encode(&[&b""[..], &b""[..]]), b",\n".to_vec());
    }

    #[test]
    fn protects_a_leading_bom_field() {
        let bom_field = &b"\xef\xbb\xbfbom"[..];
        assert_eq!(
            encode(&[bom_field]),
            b"\"\xef\xbb\xbfbom\"\n".to_vec()
        );

        let mut out = Vec::new();
        {
            let mut writer = CsvWriter::new(&mut out);
            writer.write_fields([&b"first"[..]]).expect("write succeeds");
            writer
                .write_fields([&b"\xef\xbb\xbfsecond"[..]])
                .expect("write succeeds");
        }
        assert_eq!(
            out,
            b"first\n\xef\xbb\xbfsecond\n".to_vec(),
            "only the first record needs BOM protection"
        );
    }

    #[test]
    fn rejects_records_over_the_encoded_limit() {
        let mut out = Vec::new();
        let mut writer = CsvWriter::new(&mut out).with_max_record_bytes(8);
        writer.write_fields([&b"abc"[..]]).expect("fits");
        writer.write_fields([&b"abcdefg"[..]]).expect("fits exactly");
        match writer.write_fields([&b"abcdefgh"[..]]) {
            Err(Error::RecordTooLarge { limit }) => assert_eq!(limit, 8),
            other => panic!("expected a size error, got {other:?}"),
        }
        match writer.write_fields(std::iter::empty::<&[u8]>()) {
            Err(Error::EmptyRecord) => {}
            other => panic!("expected an empty record error, got {other:?}"),
        }
    }

    struct Failing;

    impl std::io::Write for Failing {
        fn write(&mut self, _buffer: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("disk full"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("disk full"))
        }
    }

    #[test]
    fn propagates_write_and_flush_failures() {
        let mut writer = CsvWriter::new(Failing);
        match writer.write_fields([&b"a"[..]]) {
            Err(Error::Io(err)) => assert_eq!(err.kind(), std::io::ErrorKind::Other),
            other => panic!("expected a write error, got {other:?}"),
        }
        match writer.flush() {
            Err(Error::Io(_)) => {}
            other => panic!("expected a flush error, got {other:?}"),
        }
    }

    #[test]
    fn round_trips_every_tricky_field() {
        let records: Vec<Vec<Vec<u8>>> = vec![
            vec![
                b"\xef\xbb\xbfbom".to_vec(),
                b"plain".to_vec(),
                b"with,comma".to_vec(),
                b"with\"quote".to_vec(),
                b"with\r\ncrlf".to_vec(),
                b"".to_vec(),
                vec![0x00, 0xFF, 0xFE],
                b" spaced ".to_vec(),
            ],
            vec![b"".to_vec()],
            vec![b"".to_vec(), b"".to_vec()],
        ];

        let mut encoded = Vec::new();
        {
            let mut writer = CsvWriter::new(&mut encoded);
            for record in &records {
                let fields: Vec<&[u8]> = record.iter().map(Vec::as_slice).collect();
                writer.write_fields(fields.iter().copied()).expect("write succeeds");
            }
            writer.flush().expect("flush succeeds");
        }

        let mut reader = CsvReader::new(Cursor::new(encoded.clone()));
        let mut fields = Fields::new();
        let mut decoded = Vec::new();
        while let Some(len) = reader.read_record(&mut fields).expect("read succeeds") {
            assert_eq!(len, fields.len());
            decoded.push(fields.iter().map(|field| field.to_vec()).collect::<Vec<_>>());
        }
        assert_eq!(
            decoded,
            records,
            "encoded: {:?}",
            String::from_utf8_lossy(&encoded)
        );
    }

    #[test]
    fn writes_tabs_unquoted_because_the_output_is_canonical() {
        assert_eq!(
            encode(&[&b"a\tb"[..], &b"c,d"[..]]),
            b"a\tb,\"c,d\"\n".to_vec()
        );
    }

}
