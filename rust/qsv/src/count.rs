//! Count command: number of records in a CSV stream.

use std::fmt;

use crate::reader::{Error as ReaderError, Fields, RecordReader};

/// Error produced by the count command.
#[derive(Debug)]
pub enum Error {
    /// The reader failed.
    Read(ReaderError),
    /// A record's width differs from the first record's width.
    WidthMismatch { expected: usize, found: usize },
    /// The running total overflowed a u64.
    Overflow,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Read(err) => write!(f, "{err}"),
            Error::WidthMismatch { expected, found } => write!(
                f,
                "CSV error: a record holds {found} fields where the first holds {expected}"
            ),
            Error::Overflow => write!(f, "the record count does not fit in 64 bits"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Read(err) => Some(err),
            _ => None,
        }
    }
}

impl From<ReaderError> for Error {
    fn from(err: ReaderError) -> Self {
        Error::Read(err)
    }
}

/// Counts the records produced by the reader.
///
/// Counting happens while the whole stream is read and is only reported once the
/// reader succeeds, so a failure never leaves a partial total behind. Without
/// no_headers the first record is consumed as the header and is not counted, so an
/// empty stream and a header-only stream both count zero.
///
/// The first record also fixes the record width, and every later record must hold
/// the same number of fields unless flexible is set. CSV quoting stays strict in
/// either case: this only relaxes the width check.
pub fn count_records<R: RecordReader + ?Sized>(
    reader: &mut R,
    no_headers: bool,
    flexible: bool,
) -> Result<u64, Error> {
    let mut fields = Fields::new();
    let mut expected: Option<usize> = None;
    let mut counted = 0u64;
    let mut index = 0u64;
    loop {
        let width = match reader.read_record(&mut fields)? {
            Some(width) => width,
            None => break,
        };
        index = index.checked_add(1).ok_or(Error::Overflow)?;
        match expected {
            None => expected = Some(width),
            Some(expected_width) => {
                if !flexible && width != expected_width {
                    return Err(Error::WidthMismatch {
                        expected: expected_width,
                        found: width,
                    });
                }
            }
        }
        if no_headers || index > 1 {
            counted = counted.checked_add(1).ok_or(Error::Overflow)?;
        }
    }
    Ok(counted)
}

#[cfg(test)]
mod tests {
    use super::{count_records, Error};
    use crate::reader::CsvReader;
    use std::io::Cursor;

    fn count(input: &[u8], no_headers: bool, flexible: bool) -> Result<u64, Error> {
        let mut reader = CsvReader::new(Cursor::new(input.to_vec()));
        count_records(&mut reader, no_headers, flexible)
    }

    fn counted(input: &[u8], no_headers: bool, flexible: bool) -> u64 {
        count(input, no_headers, flexible).expect("count succeeds")
    }

    #[test]
    fn counts_data_records_after_the_header() {
        assert_eq!(counted(b"name,age\nada,36\ngrace,45\n", false, false), 2);
    }

    #[test]
    fn counts_zero_for_empty_and_header_only_input() {
        assert_eq!(counted(b"", false, false), 0);
        assert_eq!(counted(b"a,b,c\n", false, false), 0);
        assert_eq!(counted(b"", true, false), 0);
    }

    #[test]
    fn counts_all_records_when_no_headers() {
        assert_eq!(counted(b"1,2\n3,4\n", true, false), 2);
    }

    #[test]
    fn counts_the_last_record_without_a_terminator() {
        assert_eq!(counted(b"a\n1\n2", false, false), 2);
    }

    #[test]
    fn counts_quoted_records_with_embedded_newlines() {
        assert_eq!(
            counted(
                b"a,b\n\x22x,y\x22,\x22line\nbreak\x22\n\x22tick\x22\x22quote\x22,z\n",
                false,
                false
            ),
            2
        );
    }

    #[test]
    fn skips_physical_blank_lines() {
        assert_eq!(counted(b"a,b\n\n1,2\n\n\n3,4\n", false, false), 2);
    }

    #[test]
    fn rejects_ragged_records_unless_flexible() {
        match count(b"a,b\n1,2,3\n", false, false) {
            Err(Error::WidthMismatch { expected, found }) => {
                assert_eq!(expected, 2);
                assert_eq!(found, 3);
            }
            other => panic!("expected a width mismatch, got {other:?}"),
        }
        assert_eq!(counted(b"a,b\n1,2,3\n", false, true), 1);
        assert_eq!(counted(b"a,b\n1,2,3\n", true, true), 2);
    }

    #[test]
    fn spells_the_width_error_as_the_contract_does() {
        assert_eq!(
            count(b"a,b\n1,2,3\n", false, false)
                .expect_err("ragged records fail")
                .to_string(),
            "CSV error: a record holds 3 fields where the first holds 2"
        );
    }

    #[test]
    fn counts_a_many_row_stream() {
        let mut input = String::from("id,value\n");
        for row in 0..10_000 {
            input.push_str(&format!("{row},{}\n", row * 2));
        }
        assert_eq!(counted(input.as_bytes(), false, false), 10_000);
    }

    #[test]
    fn widens_to_the_first_record_even_without_headers() {
        match count(b"1\n1,2\n", true, false) {
            Err(Error::WidthMismatch { found, .. }) => assert_eq!(found, 2),
            other => panic!("expected a width mismatch, got {other:?}"),
        }
    }

}
