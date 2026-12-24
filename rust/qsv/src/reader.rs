//! Byte-oriented streaming CSV reader.
//!
//! The reader walks the raw input bytes once, in the chunks the underlying
//! `BufRead` hands out, and never holds more than one record. Field bytes are
//! copied into a reused [`Fields`] buffer, so arbitrary bytes survive: NUL,
//! invalid UTF-8, leading and trailing whitespace, and embedded CR or LF inside a
//! quoted field are all preserved verbatim.
//!
//! # Framing accounting
//!
//! * **Record content.** The raw size of a record counts every input byte consumed
//!   for it: field content, one byte per field delimiter, one byte per quote
//!   (opening, closing, and each half of a doubled quote), and the CR or LF bytes
//!   carried by a quoted field.
//! * **Not counted.** The terminator that ends a record (CR, LF or CRLF), the
//!   single leading UTF-8 BOM stripped at the start of the stream, and every byte
//!   of a skipped physical blank line.
//! * **Blank lines.** A terminator seen at the start of a record, with no bytes and
//!   no fields accumulated, is a physical blank line: it yields no record at all.
//!   So \n\n produces nothing while ""\n produces one record holding one empty
//!   field.
//! * **Terminators.** CR, LF and CRLF all end a record outside quotes, including
//!   when a terminator straddles two refills. A trailing CR ends its record as soon
//!   as it is read; the reader never looks past it. An immediately following LF is
//!   then swallowed as the second half of that CRLF before the next record starts.
//! * **Decoded storage.** [`Fields`] keeps decoded bytes in one `Vec<u8>` plus one
//!   end offset per field, so decoded storage never exceeds the raw content of the
//!   record and both stay inside the byte budget. The storage is reused between
//!   records, so a long stream allocates once.
//! * **Limits.** [`MAX_RECORD_BYTES`] caps the raw content of one record at 8 MiB and
//!   [`MAX_FIELDS`] caps it at 4096 fields. Both limits and every length
//!   computation are checked before a buffer grows.
//! * **Errors** report the logical record number (1-based; skipped blank lines do
//!   not count) and the absolute byte offset in the input, a stripped BOM included,
//!   of the byte that caused the failure. An unterminated quote reports the offset
//!   of the end of the input, where the quoted field was left open.

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, BufRead};

/// Raw input bytes allowed in one record, terminator excluded.
pub const MAX_RECORD_BYTES: usize = 8 * 1024 * 1024;

/// Fields allowed in one record.
pub const MAX_FIELDS: usize = 4096;

/// Projected entries one `select` command may name.
pub const MAX_PROJECTED_ENTRIES: usize = 4096;

/// Bytes allowed in one `select` selector string.
pub const MAX_SELECTOR_BYTES: usize = 16 * 1024;

/// The UTF-8 byte order mark, stripped once at the start of a stream.
pub(crate) const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Field delimiter used when the caller picks none.
pub const DEFAULT_DELIMITER: u8 = b',';

/// Error produced while reading records.
#[derive(Debug)]
pub enum Error {
    /// The underlying stream failed.
    Io(io::Error),
    /// One record's raw content grew past the byte quota.
    RecordTooLong { limit: usize, record: u64 },
    /// One record holds more fields than the quota allows.
    TooManyFields { limit: usize, record: u64 },
    /// A quote appeared after unquoted field data.
    QuoteInUnquotedField { record: u64, offset: u64 },
    /// A byte followed the closing quote of a quoted field.
    DataAfterClosingQuote { record: u64, offset: u64 },
    /// The stream ended while a quoted field was still open.
    UnterminatedQuotedField { record: u64, offset: u64 },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(err) => write!(f, "Failed to read the input: {err}"),
            Error::RecordTooLong { limit, record } => {
                write!(f, "CSV error: record {record} is longer than {limit} bytes")
            }
            Error::TooManyFields { limit, record } => {
                write!(f, "CSV error: record {record} holds more than {limit} fields")
            }
            Error::QuoteInUnquotedField { record, offset } => write!(
                f,
                "CSV error: record {record}, byte offset {offset}: a quote inside an unquoted field"
            ),
            Error::DataAfterClosingQuote { record, offset } => write!(
                f,
                "CSV error: record {record}, byte offset {offset}: text after a closing quote"
            ),
            Error::UnterminatedQuotedField { record, offset } => write!(
                f,
                "CSV error: record {record}, byte offset {offset}: the input ends inside a quoted field"
            ),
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

/// The fields of the record read most recently.
///
/// Decoded bytes live in one buffer and every field is a span into it, so the whole
/// structure is reused between records.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Fields {
    data: Vec<u8>,
    ends: Vec<usize>,
}

impl Fields {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of fields in the record that was read last.
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    /// Whether the record that was read last has no fields.
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// Bytes of the field at `index`, or None past the end of the record.
    pub fn field(&self, index: usize) -> Option<&[u8]> {
        if index >= self.ends.len() {
            return None;
        }
        let start = if index == 0 { 0 } else { self.ends[index - 1] };
        self.data.get(start..self.ends[index])
    }

    /// Every field of the record that was read last, in order.
    ///
    /// The iterator is cheap to clone, so a caller can size a record before it
    /// encodes that record.
    pub fn iter(&self) -> impl Iterator<Item = &[u8]> + Clone + '_ {
        (0..self.ends.len()).filter_map(move |index| self.field(index))
    }

    fn clear(&mut self) {
        self.data.clear();
        self.ends.clear();
    }

    /// Appends `bytes` to the field under construction.
    ///
    /// The decoded length is checked against the byte quota before the buffer grows.
    fn append(&mut self, bytes: &[u8], limit: usize, record: u64) -> Result<(), Error> {
        let exceeds = match self.data.len().checked_add(bytes.len()) {
            Some(next) => next > limit,
            None => true,
        };
        if exceeds {
            return Err(Error::RecordTooLong { limit, record });
        }
        self.data.extend_from_slice(bytes);
        Ok(())
    }

    /// Closes the field under construction at the current decoded length.
    fn end_field(&mut self, limit: usize, record: u64) -> Result<(), Error> {
        if self.ends.len() >= limit {
            return Err(Error::TooManyFields { limit, record });
        }
        self.ends.push(self.data.len());
        Ok(())
    }
}

/// Source of CSV records, one record per call.
///
/// Implementations reuse the fields buffer handed to them instead of growing it
/// without bound: the caller keeps a single [`Fields`] value alive for the whole
/// input.
pub trait RecordReader {
    /// Reads the next record into `fields` and returns its field count, or None
    /// once the input is exhausted.
    fn read_record(&mut self, fields: &mut Fields) -> Result<Option<usize>, Error>;
}

/// Parser position inside one record.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// Start of a field, where a quote may open a quoted field.
    FieldStart,
    /// Inside unquoted field data.
    Unquoted,
    /// Inside a quoted field.
    Quoted,
    /// Just past the closing quote of a quoted field.
    AfterQuote,
}

/// Result of attempting to read one record.
enum Outcome {
    Record(usize),
    Blank,
    Eof,
}

/// Whether a byte stops a run of field data.
fn is_stop(byte: u8, delimiter: u8, quoted: bool) -> bool {
    if byte == b'"' {
        return true;
    }
    if quoted {
        return false;
    }
    byte == delimiter || byte == b'\r' || byte == b'\n'
}

/// Streaming reader that turns raw bytes into CSV records.
pub struct CsvReader<R> {
    inner: R,
    /// Bytes read ahead of the parser; never more than [`BOM`].
    pending: VecDeque<u8>,
    /// Bytes of the stream the parser has consumed, BOM included.
    offset: u64,
    /// Records returned so far; skipped blank lines do not count.
    records: u64,
    /// Whether the LF of a CRLF terminator is still waiting to be swallowed.
    skip_lf: bool,
    /// Whether the leading BOM has already been considered.
    bom_checked: bool,
    delimiter: u8,
    max_record_bytes: usize,
    max_fields: usize,
}

impl<R: BufRead> CsvReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            pending: VecDeque::new(),
            offset: 0,
            records: 0,
            skip_lf: false,
            bom_checked: false,
            delimiter: DEFAULT_DELIMITER,
            max_record_bytes: MAX_RECORD_BYTES,
            max_fields: MAX_FIELDS,
        }
    }

    /// Uses `delimiter` instead of a comma.
    pub fn with_delimiter(mut self, delimiter: u8) -> Self {
        self.delimiter = delimiter;
        self
    }

    /// Lowers the record byte and field limits, for quota checks.
    #[allow(dead_code)]
    pub fn with_limits(mut self, max_record_bytes: usize, max_fields: usize) -> Self {
        self.max_record_bytes = max_record_bytes;
        self.max_fields = max_fields;
        self
    }

    /// Reads one record, skipping physical blank lines on the way.
    fn parse_record(&mut self, fields: &mut Fields) -> Result<Outcome, Error> {
        self.strip_bom()?;
        if self.skip_lf {
            self.skip_lf = false;
            if self.peek_byte()? == Some(b'\n') {
                self.take_byte();
            }
        }
        fields.clear();
        let record = self.records + 1;
        let mut raw = 0usize;
        let mut state = State::FieldStart;

        loop {
            match state {
                State::FieldStart => {
                    let byte = match self.peek_byte()? {
                        Some(byte) => byte,
                        None => {
                            if raw == 0 && fields.is_empty() {
                                return Ok(Outcome::Eof);
                            }
                            fields.end_field(self.max_fields, record)?;
                            return Ok(self.completed(fields));
                        }
                    };
                    if byte == self.delimiter {
                        self.take_byte();
                        raw += 1;
                        self.check_raw(raw, record)?;
                        fields.end_field(self.max_fields, record)?;
                    } else {
                        match byte {
                            b'"' => {
                                self.take_byte();
                                raw += 1;
                                self.check_raw(raw, record)?;
                                state = State::Quoted;
                            }
                            b'\r' => {
                                // A trailing CR ends the record right away; the LF
                                // of a CRLF is swallowed before the next record.
                                self.take_byte();
                                self.skip_lf = true;
                                return self.terminated(fields, record, raw);
                            }
                            b'\n' => {
                                self.take_byte();
                                return self.terminated(fields, record, raw);
                            }
                            _ => state = State::Unquoted,
                        }
                    }
                }
                State::Unquoted => {
                    self.copy_run(fields, &mut raw, record, false)?;
                    let byte = match self.peek_byte()? {
                        Some(byte) => byte,
                        None => {
                            fields.end_field(self.max_fields, record)?;
                            return Ok(self.completed(fields));
                        }
                    };
                    if byte == self.delimiter {
                        self.take_byte();
                        raw += 1;
                        self.check_raw(raw, record)?;
                        fields.end_field(self.max_fields, record)?;
                        state = State::FieldStart;
                    } else {
                        match byte {
                            b'"' => {
                                return Err(Error::QuoteInUnquotedField {
                                    record,
                                    offset: self.offset,
                                })
                            }
                            b'\r' => {
                                self.take_byte();
                                self.skip_lf = true;
                                fields.end_field(self.max_fields, record)?;
                                return Ok(self.completed(fields));
                            }
                            b'\n' => {
                                self.take_byte();
                                fields.end_field(self.max_fields, record)?;
                                return Ok(self.completed(fields));
                            }
                            _ => self.push_data_byte(fields, &mut raw, record)?,
                        }
                    }
                }
                State::Quoted => {
                    self.copy_run(fields, &mut raw, record, true)?;
                    match self.peek_byte()? {
                        None => {
                            return Err(Error::UnterminatedQuotedField {
                                record,
                                offset: self.offset,
                            })
                        }
                        Some(b'"') => {
                            self.take_byte();
                            raw += 1;
                            self.check_raw(raw, record)?;
                            if self.peek_byte()? == Some(b'"') {
                                // A doubled quote decodes to one quote byte.
                                self.take_byte();
                                raw += 1;
                                self.check_raw(raw, record)?;
                                fields.append(b"\"", self.max_record_bytes, record)?;
                            } else {
                                state = State::AfterQuote;
                            }
                        }
                        Some(_) => self.push_data_byte(fields, &mut raw, record)?,
                    }
                }
                State::AfterQuote => {
                    let byte = match self.peek_byte()? {
                        Some(byte) => byte,
                        None => {
                            fields.end_field(self.max_fields, record)?;
                            return Ok(self.completed(fields));
                        }
                    };
                    if byte == self.delimiter {
                        self.take_byte();
                        raw += 1;
                        self.check_raw(raw, record)?;
                        fields.end_field(self.max_fields, record)?;
                        state = State::FieldStart;
                    } else {
                        match byte {
                            b'\r' => {
                                self.take_byte();
                                self.skip_lf = true;
                                fields.end_field(self.max_fields, record)?;
                                return Ok(self.completed(fields));
                            }
                            b'\n' => {
                                self.take_byte();
                                fields.end_field(self.max_fields, record)?;
                                return Ok(self.completed(fields));
                            }
                            _ => {
                                return Err(Error::DataAfterClosingQuote {
                                    record,
                                    offset: self.offset,
                                })
                            }
                        }
                    }
                }
            }
        }
    }

    /// Ends the record whose terminator was just consumed, or reports it as a
    /// skipped physical blank line.
    fn terminated(
        &mut self,
        fields: &mut Fields,
        record: u64,
        raw: usize,
    ) -> Result<Outcome, Error> {
        if raw == 0 && fields.is_empty() {
            return Ok(Outcome::Blank);
        }
        fields.end_field(self.max_fields, record)?;
        Ok(self.completed(fields))
    }

    fn completed(&mut self, fields: &Fields) -> Outcome {
        self.records += 1;
        Outcome::Record(fields.len())
    }

    /// Consumes the peeked byte as field data after checking the byte quota.
    fn push_data_byte(
        &mut self,
        fields: &mut Fields,
        raw: &mut usize,
        record: u64,
    ) -> Result<(), Error> {
        let next = (*raw)
            .checked_add(1)
            .ok_or(Error::RecordTooLong {
                limit: self.max_record_bytes,
                record,
            })?;
        self.check_raw(next, record)?;
        if let Some(byte) = self.take_byte_value() {
            fields.append(&[byte], self.max_record_bytes, record)?;
            *raw = next;
        }
        Ok(())
    }

    /// Copies a run of plain field data, stopping at the first framing byte.
    ///
    /// At most `max_record_bytes - raw` bytes are taken, so the decoded buffers
    /// are sized by the checked quota rather than by the chunk the underlying reader
    /// happened to hand out.
    fn copy_run(
        &mut self,
        fields: &mut Fields,
        raw: &mut usize,
        record: u64,
        quoted: bool,
    ) -> Result<(), Error> {
        let delimiter = self.delimiter;
        loop {
            // The lookahead buffer holds at most one byte, so it is drained one byte
            // at a time; the borrow ends before the field buffer grows.
            let byte = match self.pending.front() {
                Some(&byte) => byte,
                None => break,
            };
            if is_stop(byte, delimiter, quoted) {
                return Ok(());
            }
            self.push_data_byte(fields, raw, record)?;
        }
        loop {
            let allowed = self.max_record_bytes.saturating_sub(*raw);
            if allowed == 0 {
                return Ok(());
            }
            let limit = self.max_record_bytes;
            let (end, stopped) = {
                let buffer = self.inner.fill_buf()?;
                if buffer.is_empty() {
                    return Ok(());
                }
                let span = buffer.len().min(allowed);
                let stop = buffer[..span]
                    .iter()
                    .position(|byte| is_stop(*byte, delimiter, quoted));
                let end = stop.unwrap_or(span);
                if end > 0 {
                    fields.append(&buffer[..end], limit, record)?;
                }
                (end, stop.is_some())
            };
            if end == 0 {
                return Ok(());
            }
            self.inner.consume(end);
            self.offset += end as u64;
            *raw += end;
            if stopped {
                return Ok(());
            }
        }
    }

    /// Strips a single leading BOM, tolerating a BOM split across refills.
    fn strip_bom(&mut self) -> io::Result<()> {
        if self.bom_checked {
            return Ok(());
        }
        self.fill_pending(1)?;
        if self.pending.front() != Some(&BOM[0]) {
            self.bom_checked = true;
            return Ok(());
        }
        self.fill_pending(2)?;
        if self.pending.get(1) != Some(&BOM[1]) {
            self.bom_checked = true;
            return Ok(());
        }
        self.fill_pending(3)?;
        if self.pending.get(2) != Some(&BOM[2]) {
            self.bom_checked = true;
            return Ok(());
        }
        self.bom_checked = true;
        for _ in 0..BOM.len() {
            self.pending.pop_front();
        }
        self.offset += BOM.len() as u64;
        Ok(())
    }

    /// Copies at least `want` bytes of lookahead, as far as the stream supplies.
    fn fill_pending(&mut self, want: usize) -> io::Result<()> {
        while self.pending.len() < want {
            let take = {
                let buffer = self.inner.fill_buf()?;
                if buffer.is_empty() {
                    return Ok(());
                }
                let take = (want - self.pending.len()).min(buffer.len());
                self.pending.extend(buffer[..take].iter().copied());
                take
            };
            self.inner.consume(take);
        }
        Ok(())
    }

    fn peek_byte(&mut self) -> io::Result<Option<u8>> {
        self.fill_pending(1)?;
        Ok(self.pending.front().copied())
    }

    /// Consumes one byte of lookahead and counts it as read.
    fn take_byte_value(&mut self) -> Option<u8> {
        let byte = self.pending.pop_front()?;
        self.offset += 1;
        Some(byte)
    }

    fn take_byte(&mut self) {
        let _ = self.take_byte_value();
    }

    fn check_raw(&self, raw: usize, record: u64) -> Result<(), Error> {
        if raw > self.max_record_bytes {
            return Err(Error::RecordTooLong {
                limit: self.max_record_bytes,
                record,
            });
        }
        Ok(())
    }
}

impl<R: BufRead> RecordReader for CsvReader<R> {
    fn read_record(&mut self, fields: &mut Fields) -> Result<Option<usize>, Error> {
        loop {
            match self.parse_record(fields)? {
                Outcome::Record(len) => return Ok(Some(len)),
                Outcome::Blank => continue,
                Outcome::Eof => return Ok(None),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CsvReader, Error, Fields, RecordReader, MAX_FIELDS, MAX_RECORD_BYTES};
    use std::io::{BufRead, Cursor};

    /// `BufRead` adapter that hands out at most `chunk` bytes per refill, so a
    /// test can split the stream at every framing boundary.
    struct Trickle {
        data: Vec<u8>,
        position: usize,
        chunk: usize,
    }

    impl Trickle {
        fn new(data: &[u8], chunk: usize) -> Self {
            Self {
                data: data.to_vec(),
                position: 0,
                chunk,
            }
        }
    }

    impl std::io::Read for Trickle {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let remaining = self.data.len() - self.position;
            let take = remaining.min(self.chunk).min(buffer.len());
            buffer[..take].copy_from_slice(&self.data[self.position..self.position + take]);
            self.position += take;
            Ok(take)
        }
    }

    impl BufRead for Trickle {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            let end = (self.position + self.chunk).min(self.data.len());
            Ok(&self.data[self.position..end])
        }

        fn consume(&mut self, amount: usize) {
            self.position = (self.position + amount).min(self.data.len());
        }
    }

    fn read_all_with<R: BufRead>(input: R) -> Vec<Vec<Vec<u8>>> {
        let mut reader = CsvReader::new(input);
        let mut fields = Fields::new();
        let mut records = Vec::new();
        while let Some(len) = reader.read_record(&mut fields).expect("read succeeds") {
            assert_eq!(len, fields.len());
            records.push(fields.iter().map(|field| field.to_vec()).collect::<Vec<_>>());
        }
        records
    }

    fn read_all(input: &[u8]) -> Vec<Vec<Vec<u8>>> {
        read_all_with(Cursor::new(input.to_vec()))
    }

    fn record(fields: &[&str]) -> Vec<Vec<u8>> {
        fields
            .iter()
            .map(|field| field.as_bytes().to_vec())
            .collect()
    }

    fn read_error(input: &[u8]) -> Error {
        let mut reader = CsvReader::new(Cursor::new(input.to_vec()));
        let mut fields = Fields::new();
        loop {
            match reader.read_record(&mut fields) {
                Err(err) => return err,
                Ok(None) => panic!("expected an error, got the end of the input"),
                Ok(Some(_)) => {}
            }
        }
    }

    #[test]
    fn reads_comma_separated_fields() {
        assert_eq!(
            read_all(b"a,b,c\n1,2,3\n"),
            vec![record(&["a", "b", "c"]), record(&["1", "2", "3"])]
        );
    }

    #[test]
    fn preserves_empty_fields_and_whitespace() {
        assert_eq!(read_all(b" a , ,b\n"), vec![record(&[" a ", " ", "b"])]);
        assert_eq!(read_all(b",a,,\n"), vec![record(&["", "a", "", ""])]);
    }

    #[test]
    fn skips_physical_blank_lines() {
        assert_eq!(
            read_all(b"\n\n\na,b\n\n1,2\r\n\r\n"),
            vec![record(&["a", "b"]), record(&["1", "2"])]
        );
        assert!(read_all(b"\r\n\r\n\n").is_empty());
        assert!(read_all(b"").is_empty());
    }

    #[test]
    fn quoted_empty_field_is_a_record() {
        assert_eq!(read_all(b"\x22\x22\n"), vec![record(&[""])]);
    }

    #[test]
    fn accepts_cr_lf_and_crlf_terminators() {
        assert_eq!(
            read_all(b"a\rb\r\nc\nd"),
            vec![
                record(&["a"]),
                record(&["b"]),
                record(&["c"]),
                record(&["d"]),
            ]
        );
    }

    #[test]
    fn splits_framing_boundaries_across_refills() {
        for chunk in 1..=6 {
            assert_eq!(
                read_all_with(Trickle::new(b"a,b\r\nc,d\re,f\n", chunk)),
                vec![
                    record(&["a", "b"]),
                    record(&["c", "d"]),
                    record(&["e", "f"]),
                ],
                "chunk {chunk}"
            );
            assert_eq!(
                read_all_with(Trickle::new(b"\"a\r\nb\",c\r\n", chunk)),
                vec![record(&["a\r\nb", "c"])],
                "chunk {chunk}"
            );
            assert_eq!(
                read_all_with(Trickle::new(b"x,y\r", chunk)),
                vec![record(&["x", "y"])],
                "chunk {chunk}"
            );
        }
    }

    #[test]
    fn decodes_doubled_quotes() {
        assert_eq!(
            read_all(b"\x22a\x22\x22b\x22,c\n"),
            vec![record(&["a\"b", "c"])]
        );
        assert_eq!(
            read_all(b"\x22\x22\x22\x22\n"),
            vec![record(&["\""])]
        );
    }

    #[test]
    fn preserves_nul_and_invalid_utf8_bytes() {
        assert_eq!(
            read_all(b"\x00\xff,\xfe\x00\n"),
            vec![vec![vec![0x00, 0xFF], vec![0xFE, 0x00]]]
        );
        assert_eq!(
            read_all(b"\"\x00\xff\"\n"),
            vec![vec![vec![0x00, 0xFF]]]
        );
    }

    #[test]
    fn preserves_cr_and_lf_inside_quotes() {
        assert_eq!(
            read_all(b"\"a\rb\",c\n"),
            vec![record(&["a\rb", "c"])]
        );
        assert_eq!(
            read_all(b"\"a\nb\",c\n"),
            vec![record(&["a\nb", "c"])]
        );
        assert_eq!(
            read_all(b"\"a\r\nb\"\r\n"),
            vec![record(&["a\r\nb"])]
        );
    }

    #[test]
    fn accepts_a_final_closing_quote_and_eof_without_terminator() {
        assert_eq!(read_all(b"\"abc\""), vec![record(&["abc"])]);
        assert_eq!(read_all(b"a,b"), vec![record(&["a", "b"])]);
        assert_eq!(
            read_all(b"\"abc\",def"),
            vec![record(&["abc", "def"])]
        );
        assert_eq!(read_all(b"a\r"), vec![record(&["a"])]);
    }

    #[test]
    fn strips_one_leading_bom_only() {
        assert_eq!(
            read_all(b"\xef\xbb\xbfa,b\n"),
            vec![record(&["a", "b"])]
        );
        assert_eq!(
            read_all(b"\xef\xbb\xbf\xef\xbb\xbfa\n"),
            vec![vec![vec![0xEF, 0xBB, 0xBF, b'a']]]
        );
        assert_eq!(
            read_all(b"\xef\xbba\n"),
            vec![vec![vec![0xEF, 0xBB, b'a']]]
        );
        assert!(read_all(b"\xef\xbb\xbf").is_empty());
        assert_eq!(
            read_all(b"a,\xef\xbb\xbf\n"),
            vec![vec![vec![b'a'], vec![0xEF, 0xBB, 0xBF]]]
        );
    }

    #[test]
    fn strips_a_bom_split_across_refills() {
        for chunk in 1..=3 {
            assert_eq!(
                read_all_with(Trickle::new(b"\xef\xbb\xbfa,b\n", chunk)),
                vec![record(&["a", "b"])],
                "chunk {chunk}"
            );
        }
    }

    #[test]
    fn rejects_a_quote_inside_unquoted_data() {
        match read_error(b"ab\"c\n") {
            Error::QuoteInUnquotedField { record, offset } => {
                assert_eq!(record, 1);
                assert_eq!(offset, 2);
            }
            other => panic!("expected an unquoted quote error, got {other:?}"),
        }
    }

    #[test]
    fn rejects_data_after_a_closing_quote() {
        match read_error(b"\"ab\"c\n") {
            Error::DataAfterClosingQuote { record, offset } => {
                assert_eq!(record, 1);
                assert_eq!(offset, 4);
            }
            other => panic!("expected a trailing data error, got {other:?}"),
        }
    }

    #[test]
    fn reports_the_end_of_the_input_for_an_open_quote() {
        match read_error(b"a,\"bc") {
            Error::UnterminatedQuotedField { record, offset } => {
                assert_eq!(record, 1);
                assert_eq!(offset, 5);
            }
            other => panic!("expected an unterminated quote error, got {other:?}"),
        }
    }

    #[test]
    fn reports_the_end_of_the_input_after_a_long_prefix() {
        match read_error(b"a,b\n\"a longer prefix") {
            Error::UnterminatedQuotedField { record, offset } => {
                assert_eq!(record, 2);
                assert_eq!(offset, 20);
            }
            other => panic!("expected an unterminated quote error, got {other:?}"),
        }
    }

    #[test]
    fn reports_the_logical_record_and_offset() {
        match read_error(b"a,b\n\nc,d\ne\"f\n") {
            Error::QuoteInUnquotedField { record, offset } => {
                assert_eq!(record, 3);
                assert_eq!(offset, 10);
            }
            other => panic!("expected an unquoted quote error, got {other:?}"),
        }
    }

    #[test]
    fn enforces_the_raw_byte_limit() {
        let mut reader = CsvReader::new(Cursor::new(b"abcd\n".to_vec())).with_limits(3, MAX_FIELDS);
        let mut fields = Fields::new();
        match reader.read_record(&mut fields) {
            Err(err @ Error::RecordTooLong { limit, record }) => {
                assert_eq!(limit, 3);
                assert_eq!(record, 1);
                assert_eq!(err.to_string(), "CSV error: record 1 is longer than 3 bytes");
            }
            other => panic!("expected a record length error, got {other:?}"),
        }
    }

    #[test]
    fn accepts_a_record_exactly_at_the_byte_limit() {
        let mut reader = CsvReader::new(Cursor::new(b"a,bc\n".to_vec())).with_limits(4, MAX_FIELDS);
        let mut fields = Fields::new();
        assert_eq!(reader.read_record(&mut fields).unwrap(), Some(2));
        assert_eq!(
            fields.iter().map(|field| field.to_vec()).collect::<Vec<_>>(),
            record(&["a", "bc"])
        );
    }

    #[test]
    fn enforces_the_field_limit() {
        let mut reader =
            CsvReader::new(Cursor::new(b"a,b,c\n".to_vec())).with_limits(MAX_RECORD_BYTES, 2);
        let mut fields = Fields::new();
        match reader.read_record(&mut fields) {
            Err(err @ Error::TooManyFields { limit, record }) => {
                assert_eq!(limit, 2);
                assert_eq!(record, 1);
                assert_eq!(err.to_string(), "CSV error: record 1 holds more than 2 fields");
            }
            other => panic!("expected a field count error, got {other:?}"),
        }
    }

    #[test]
    fn splits_on_a_custom_delimiter() {
        let mut reader = CsvReader::new(Cursor::new(b"a\tb\tc\n".to_vec())).with_delimiter(b'\t');
        let mut fields = Fields::new();
        assert_eq!(reader.read_record(&mut fields).unwrap(), Some(3));
        assert_eq!(
            fields.iter().map(|field| field.to_vec()).collect::<Vec<_>>(),
            record(&["a", "b", "c"])
        );
    }

    #[test]
    fn reuses_one_record_buffer_across_records() {
        let mut reader = CsvReader::new(Cursor::new(b"a,b,c,d\n1\n".to_vec()));
        let mut fields = Fields::new();
        assert_eq!(reader.read_record(&mut fields).unwrap(), Some(4));
        assert_eq!(fields.field(3), Some(&b"d"[..]));
        assert_eq!(reader.read_record(&mut fields).unwrap(), Some(1));
        assert_eq!(fields.len(), 1);
        assert_eq!(fields.field(1), None);
        assert_eq!(reader.read_record(&mut fields).unwrap(), None);
    }

    #[test]
    fn spells_quote_errors_as_the_contract_does() {
        assert_eq!(
            read_error(b"ab\"c\n").to_string(),
            "CSV error: record 1, byte offset 2: a quote inside an unquoted field"
        );
        assert_eq!(
            read_error(b"\"ab\"c\n").to_string(),
            "CSV error: record 1, byte offset 4: text after a closing quote"
        );
        assert_eq!(
            read_error(b"a,\"bc").to_string(),
            "CSV error: record 1, byte offset 5: the input ends inside a quoted field"
        );
    }

}
