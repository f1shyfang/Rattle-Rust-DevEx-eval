//! Slice command: a zero-based half-open range of data records.
//!
//! Slicing counts data records, so the header is never part of the range and the
//! header is written whenever the input has one, even when the range turns out
//! empty. The input is always drained, so a malformed record late in a skipped
//! part of the stream is still reported.
//!
//! Every explicit operand is parsed as a nonnegative integer below 2^63 before the
//! input is opened; an operand past that is a usage failure. The bounds computed
//! from valid operands keep their own checked semantics here, so combining two
//! large operands is a runtime failure rather than a usage failure.

use std::fmt;

use crate::reader::{Error as ReaderError, Fields, RecordReader};
use crate::writer::{CsvWriter, Error as WriterError};

/// A resolved range of data records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    /// First data record to write, zero-based.
    start: u64,
    /// One past the last data record to write; None means the end of the input.
    end: Option<u64>,
    /// When set, the records the range leaves out are written instead.
    invert: bool,
}

impl Bounds {
    /// Resolves the bounds given on the command line.
    ///
    /// Every explicit bound is checked here: an index cannot be combined with any
    /// other bound, an end cannot be combined with a length, the range must not
    /// run backwards, and a computed bound must not leave 64 bits.
    pub fn new(
        start: Option<u64>,
        end: Option<u64>,
        len: Option<u64>,
        index: Option<u64>,
        invert: bool,
    ) -> Result<Self, Error> {
        if let Some(index) = index {
            if start.is_some() || end.is_some() || len.is_some() {
                return Err(Error::IndexConflict);
            }
            let end = index.checked_add(1).ok_or(Error::Overflow)?;
            return Ok(Self {
                start: index,
                end: Some(end),
                invert,
            });
        }
        let start = start.unwrap_or(0);
        let end = match (end, len) {
            (Some(_), Some(_)) => return Err(Error::EndWithLen),
            (None, Some(len)) => Some(start.checked_add(len).ok_or(Error::Overflow)?),
            (bound, None) => bound,
        };
        if let Some(end) = end {
            if start > end {
                return Err(Error::StartAfterEnd { start, end });
            }
        }
        Ok(Self { start, end, invert })
    }

    /// Whether the data record at zero-based position selects into the output.
    pub fn selects(&self, index: u64) -> bool {
        let inside = index >= self.start && self.end.is_none_or(|end| index < end);
        inside != self.invert
    }
}

/// Error produced by the slice command.
#[derive(Debug)]
pub enum Error {
    /// The reader failed.
    Read(ReaderError),
    /// The writer failed.
    Write(WriterError),
    /// An index was combined with an explicit range.
    IndexConflict,
    /// An end was combined with a length.
    EndWithLen,
    /// The range ends before it starts.
    StartAfterEnd { start: u64, end: u64 },
    /// A computed bound does not fit in 64 bits.
    Overflow,
    /// A record's width differs from the first record's width.
    WidthMismatch { expected: usize, found: usize },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Read(err) => write!(f, "{err}"),
            Error::Write(err) => write!(f, "{err}"),
            Error::IndexConflict => write!(
                f,
                "slice: --index cannot be used with --start, --end or --len"
            ),
            Error::EndWithLen => {
                write!(f, "slice: --end and --len cannot be used at the same time")
            }
            Error::StartAfterEnd { start, end } => {
                write!(f, "slice: the range starts at {start} and ends before {end}")
            }
            Error::Overflow => write!(f, "slice: the bounds do not fit in 64 bits"),
            Error::WidthMismatch { expected, found } => write!(
                f,
                "CSV error: a record holds {found} fields where the first holds {expected}"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Read(err) => Some(err),
            Error::Write(err) => Some(err),
            _ => None,
        }
    }
}

impl From<ReaderError> for Error {
    fn from(err: ReaderError) -> Self {
        Error::Read(err)
    }
}

impl From<WriterError> for Error {
    fn from(err: WriterError) -> Self {
        Error::Write(err)
    }
}

/// Writes the records of the input that the bounds select.
///
/// The header, when the input has one and headers are enabled, is written first and
/// is never part of the range. Only written records are checked against the width
/// of the first record; skipped records are still parsed strictly, so quoting and
/// the record quotas hold for the whole input. Records are written as they are
/// read, so a failure late in a stream keeps the complete records already written.
pub fn run<R, W>(
    reader: &mut R,
    writer: &mut CsvWriter<W>,
    no_headers: bool,
    bounds: Bounds,
) -> Result<(), Error>
where
    R: RecordReader + ?Sized,
    W: std::io::Write,
{
    let mut fields = Fields::new();
    let mut reference: Option<usize> = None;
    let mut record = 0u64;
    let mut data = 0u64;
    loop {
        let found = match reader.read_record(&mut fields)? {
            Some(found) => found,
            None => return Ok(()),
        };
        record += 1;
        let expected = *reference.get_or_insert(found);
        if !no_headers && record == 1 {
            writer.write_fields(fields.iter())?;
            continue;
        }
        let selected = bounds.selects(data);
        data += 1;
        if !selected {
            continue;
        }
        if found != expected {
            return Err(Error::WidthMismatch { expected, found });
        }
        writer.write_fields(fields.iter())?;
    }
}

#[cfg(test)]
mod tests {
    use super::{run, Bounds, Error};
    use crate::reader::CsvReader;
    use crate::writer::CsvWriter;
    use std::io::Cursor;

    fn bounds(
        start: Option<u64>,
        end: Option<u64>,
        len: Option<u64>,
        index: Option<u64>,
        invert: bool,
    ) -> Result<Bounds, Error> {
        Bounds::new(start, end, len, index, invert)
    }

    fn slice(input: &[u8], no_headers: bool, bounds: Bounds) -> Result<Vec<u8>, Error> {
        let mut reader = CsvReader::new(Cursor::new(input.to_vec()));
        let mut out = Vec::new();
        {
            let mut writer = CsvWriter::new(&mut out);
            run(&mut reader, &mut writer, no_headers, bounds)?;
            writer.flush().expect("flush succeeds");
        }
        Ok(out)
    }

    fn sliced(input: &[u8], no_headers: bool, bounds: Bounds) -> String {
        String::from_utf8(slice(input, no_headers, bounds).expect("slice succeeds"))
            .expect("output is text")
    }

    const INPUT: &[u8] = b"name\n0\n1\n2\n3\n";

    #[test]
    fn defaults_to_the_whole_input() {
        assert_eq!(
            sliced(INPUT, false, bounds(None, None, None, None, false).expect("bounds")),
            "name\n0\n1\n2\n3\n"
        );
        assert_eq!(
            sliced(INPUT, true, bounds(None, None, None, None, false).expect("bounds")),
            "name\n0\n1\n2\n3\n"
        );
    }

    #[test]
    fn selects_a_half_open_range_of_data_records() {
        assert_eq!(
            sliced(INPUT, false, bounds(Some(1), Some(3), None, None, false).expect("bounds")),
            "name\n1\n2\n"
        );
        assert_eq!(
            sliced(INPUT, false, bounds(Some(2), None, None, None, false).expect("bounds")),
            "name\n2\n3\n"
        );
        assert_eq!(
            sliced(INPUT, false, bounds(None, Some(1), None, None, false).expect("bounds")),
            "name\n0\n"
        );
        assert_eq!(
            sliced(INPUT, false, bounds(Some(1), None, Some(2), None, false).expect("bounds")),
            "name\n1\n2\n"
        );
        assert_eq!(
            sliced(INPUT, false, bounds(None, None, None, Some(3), false).expect("bounds")),
            "name\n3\n"
        );
    }

    #[test]
    fn clips_at_the_end_of_the_input() {
        assert_eq!(
            sliced(INPUT, false, bounds(Some(9), None, None, None, false).expect("bounds")),
            "name\n"
        );
        assert_eq!(
            sliced(INPUT, false, bounds(None, None, None, Some(9), false).expect("bounds")),
            "name\n"
        );
        assert_eq!(
            sliced(INPUT, false, bounds(Some(2), Some(99), None, None, false).expect("bounds")),
            "name\n2\n3\n"
        );
    }

    #[test]
    fn an_empty_range_keeps_only_the_header() {
        assert_eq!(
            sliced(INPUT, false, bounds(None, None, Some(0), None, false).expect("bounds")),
            "name\n"
        );
        assert_eq!(
            sliced(INPUT, true, bounds(None, None, Some(0), None, false).expect("bounds")),
            ""
        );
        assert_eq!(
            sliced(b"", false, bounds(None, None, None, None, false).expect("bounds")),
            ""
        );
    }

    #[test]
    fn inverts_the_range() {
        assert_eq!(
            sliced(INPUT, false, bounds(Some(1), Some(3), None, None, true).expect("bounds")),
            "name\n0\n3\n"
        );
        assert_eq!(
            sliced(INPUT, false, bounds(None, None, None, None, true).expect("bounds")),
            "name\n"
        );
        assert_eq!(
            sliced(INPUT, false, bounds(Some(0), None, None, None, true).expect("bounds")),
            "name\n"
        );
    }

    #[test]
    fn rejects_conflicting_and_backwards_bounds() {
        assert!(matches!(
            bounds(Some(0), None, None, Some(1), false),
            Err(Error::IndexConflict)
        ));
        assert!(matches!(
            bounds(None, Some(1), None, Some(1), false),
            Err(Error::IndexConflict)
        ));
        assert!(matches!(
            bounds(None, None, Some(1), Some(1), false),
            Err(Error::IndexConflict)
        ));
        assert!(matches!(
            bounds(Some(1), Some(1), Some(1), None, false),
            Err(Error::EndWithLen)
        ));
        assert!(matches!(
            bounds(Some(3), Some(1), None, None, false),
            Err(Error::StartAfterEnd { start: 3, end: 1 })
        ));
        assert!(matches!(
            bounds(Some(u64::MAX), None, Some(1), None, false),
            Err(Error::Overflow)
        ));
        assert!(matches!(
            bounds(None, None, None, Some(u64::MAX), false),
            Err(Error::Overflow)
        ));
    }

    #[test]
    fn checks_the_width_of_written_records_only() {
        let input = b"a,b\n1,2\n3,4,5\n6,7\n";
        // The third data record is skipped, so its width is never checked.
        assert_eq!(
            sliced(input, false, bounds(Some(2), Some(3), None, None, false).expect("bounds")),
            "a,b\n6,7\n"
        );
        match slice(input, false, bounds(Some(0), Some(2), None, None, false).expect("bounds")) {
            Err(Error::WidthMismatch { expected, found }) => {
                assert_eq!(expected, 2);
                assert_eq!(found, 3);
            }
            other => panic!("expected a width mismatch, got {other:?}"),
        }
    }

    #[test]
    fn rejects_malformed_records_even_when_skipped() {
        let input = b"a\n1\n2\"x\n";
        assert!(matches!(
            slice(input, false, bounds(Some(0), Some(1), None, None, false).expect("bounds")),
            Err(Error::Read(_))
        ));
    }

    #[test]
    fn spells_each_failure_as_the_contract_does() {
        assert_eq!(
            bounds(Some(0), None, None, Some(1), false)
                .expect_err("conflict")
                .to_string(),
            "slice: --index cannot be used with --start, --end or --len"
        );
        assert_eq!(
            bounds(None, Some(1), Some(1), None, false)
                .expect_err("end with len")
                .to_string(),
            "slice: --end and --len cannot be used at the same time"
        );
        assert_eq!(
            bounds(Some(3), Some(1), None, None, false)
                .expect_err("backwards")
                .to_string(),
            "slice: the range starts at 3 and ends before 1"
        );
    }

}
