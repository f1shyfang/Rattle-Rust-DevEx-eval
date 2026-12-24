//! Select command: project columns by position, name or range.
//!
//! A selection is resolved once against the first record and the resulting
//! projection is applied to every record, so a stream is written as it is read.
//! Resolution happens before the header is written, so a bad selector never
//! leaves partial output behind.
//!
//! # Selection syntax
//!
//! A selection is a comma-separated list of selectors. Each selector is one of:
//!
//! * a one-based column position, such as 2;
//! * an underscore, the last column;
//! * an ASCII header name, resolved to its first occurrence;
//! * an inclusive range of two endpoints, such as 2-5, written in reverse when
//!   the first endpoint is past the second, such as 5-2, and allowed to leave one
//!   endpoint open, such as 3- or -3.
//!
//! Selectors keep their written order and may repeat. A leading '!' complements
//! the whole list: the columns it leaves out are then written in input order.
//!
//! Malformed grammar is a usage failure. Column zero, a number that leaves the
//! number type, a position past the width, an unknown name, a name without a
//! header and the selector quotas are semantic failures reported with status 1.
//! Every one of them is decided before the header is written.

use std::fmt;

use crate::reader::{
    Error as ReaderError, Fields, RecordReader, MAX_PROJECTED_ENTRIES, MAX_SELECTOR_BYTES,
};
use crate::writer::{CsvWriter, Error as WriterError};

/// Reason for a selection whose grammar this rewrite does not read.
pub const UNSUPPORTED_SELECTOR: &str =
    "unsupported selector; this rewrite reads positions, names, ranges and one leading !";

/// Reason for a selection that names nothing at all.
pub const EMPTY_SELECTION: &str = "the selection is empty";

/// Why a selection string was rejected before the input was opened.
#[derive(Debug)]
pub enum ParseError {
    /// Malformed grammar, reported as a usage failure.
    Grammar(&'static str),
    /// A semantic failure, reported like any other runtime failure.
    Semantic(Error),
}

/// One entry of a selection list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Selector {
    /// A one-based column position.
    Position(usize),
    /// The last column.
    Last,
    /// A header name, resolved to its first occurrence.
    Name(String),
    /// Two inclusive endpoints.
    Range { start: Endpoint, end: Endpoint },
}

/// One endpoint of a range.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Endpoint {
    /// The endpoint was left out and is filled in by the range default.
    Open,
    /// A one-based column position.
    Position(usize),
    /// The last column.
    Last,
    /// A header name.
    Name(String),
}

/// A selection list that has been parsed but not resolved against a header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    complement: bool,
    selectors: Vec<Selector>,
}

impl Selection {
    /// Parses a selection list.
    ///
    /// Only syntax, the selector length quota and the unreadable numbers are
    /// decided here: positions, names and the number of projected entries need a
    /// first record to resolve.
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        if text.len() > MAX_SELECTOR_BYTES {
            return Err(ParseError::Semantic(Error::TooLong {
                limit: MAX_SELECTOR_BYTES,
            }));
        }
        let (complement, body) = match text.strip_prefix('!') {
            Some(body) => (true, body),
            None => (false, text),
        };
        if body.is_empty() {
            return Err(ParseError::Grammar(EMPTY_SELECTION));
        }
        let mut selectors = Vec::new();
        for token in body.split(',') {
            selectors.push(parse_selector(token)?);
        }
        Ok(Self {
            complement,
            selectors,
        })
    }

    /// Resolves the selection against the first record of the input.
    ///
    /// Without headers the first record is just data, so only positions, the last
    /// column and ranges are available: a name has nothing to resolve to.
    pub fn resolve(&self, header: &Fields, no_headers: bool) -> Result<Projection, Error> {
        if no_headers && self.names().next().is_some() {
            return Err(Error::HeaderlessName);
        }
        let width = header.len();
        let mut slots: Vec<Option<usize>> = Vec::new();
        for selector in &self.selectors {
            match selector {
                Selector::Position(position) => {
                    push_slot(&mut slots, Some(column(*position, width)?))?;
                }
                Selector::Last => push_slot(&mut slots, Some(last_column(width)?))?,
                Selector::Name(name) => push_slot(&mut slots, Some(lookup(name, header)?))?,
                Selector::Range { start, end } => {
                    let first = column_of(start, header, 1)?;
                    let last = column_of(end, header, width)?;
                    if first <= last {
                        for position in first..=last {
                            push_slot(&mut slots, Some(position - 1))?;
                        }
                    } else {
                        for position in (last..=first).rev() {
                            push_slot(&mut slots, Some(position - 1))?;
                        }
                    }
                }
            }
        }
        if self.complement {
            let mut selected = vec![false; width];
            for slot in &slots {
                if let Some(position) = slot {
                    selected[*position] = true;
                }
            }
            slots.clear();
            for position in 1..=width {
                if !selected[position - 1] {
                    push_slot(&mut slots, Some(position - 1))?;
                }
            }
            if slots.is_empty() {
                // Every column is left out, so the record keeps one empty field:
                // a record with no fields cannot be written as CSV at all.
                push_slot(&mut slots, None)?;
            }
        }
        Ok(Projection { slots })
    }

    /// The header names the selection mentions, in written order.
    fn names(&self) -> impl Iterator<Item = &str> {
        self.selectors.iter().filter_map(|selector| match selector {
            Selector::Name(name) => Some(name.as_str()),
            Selector::Range { start, end } => match (start, end) {
                (Endpoint::Name(name), _) => Some(name.as_str()),
                (_, Endpoint::Name(name)) => Some(name.as_str()),
                _ => None,
            },
            _ => None,
        })
    }
}

/// Columns of one record, in output order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Projection {
    /// Zero-based column indices; None stands for a field that is always empty.
    slots: Vec<Option<usize>>,
}

impl Projection {
    /// Fields of the record to write, in output order.
    pub fn fields<'a>(&'a self, record: &'a Fields) -> impl Iterator<Item = &'a [u8]> + Clone + 'a {
        self.slots.iter().map(move |slot| match slot {
            Some(position) => record.field(*position).unwrap_or(&[]),
            None => &[],
        })
    }
}

/// Parses one selector of a selection list.
fn parse_selector(token: &str) -> Result<Selector, ParseError> {
    if token.is_empty() {
        return Err(ParseError::Grammar(UNSUPPORTED_SELECTOR));
    }
    if let Some(position) = parse_position(token)? {
        return Ok(Selector::Position(position));
    }
    if token == "_" {
        return Ok(Selector::Last);
    }
    if token.contains('-') {
        return parse_range(token);
    }
    Ok(Selector::Name(parse_name(token)?))
}

/// Parses an inclusive range, either endpoint being left open.
fn parse_range(token: &str) -> Result<Selector, ParseError> {
    let mut parts = token.split('-');
    let start = parts.next().unwrap_or_default();
    let end = parts.next().unwrap_or_default();
    if parts.next().is_some() || (start.is_empty() && end.is_empty()) {
        return Err(ParseError::Grammar(UNSUPPORTED_SELECTOR));
    }
    Ok(Selector::Range {
        start: parse_endpoint(start)?,
        end: parse_endpoint(end)?,
    })
}

fn parse_endpoint(token: &str) -> Result<Endpoint, ParseError> {
    if token.is_empty() {
        return Ok(Endpoint::Open);
    }
    if let Some(position) = parse_position(token)? {
        return Ok(Endpoint::Position(position));
    }
    if token == "_" {
        return Ok(Endpoint::Last);
    }
    Ok(Endpoint::Name(parse_name(token)?))
}

/// Reads a one-based column position, rejecting zero and a number that leaves the
/// number type as semantic failures.
fn parse_position(token: &str) -> Result<Option<usize>, ParseError> {
    if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(None);
    }
    let position: usize = token
        .parse()
        .map_err(|_| ParseError::Semantic(Error::NumberOverflow))?;
    if position == 0 {
        return Err(ParseError::Semantic(Error::ZeroPosition));
    }
    Ok(Some(position))
}

/// Accepts a plain printable ASCII header name and rejects richer selectors.
fn parse_name(token: &str) -> Result<String, ParseError> {
    let unsupported = token.is_empty()
        || token.contains('"')
        || token.contains('\'')
        || token.contains('/')
        || token.contains('[')
        || token.contains(']')
        || token.contains('!')
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_graphic() || byte == b' ');
    if unsupported {
        return Err(ParseError::Grammar(UNSUPPORTED_SELECTOR));
    }
    Ok(token.to_owned())
}

/// Resolves a one-based position against the width of the first record.
fn column(position: usize, width: usize) -> Result<usize, Error> {
    if position == 0 || position > width {
        return Err(Error::OutOfRange { position, width });
    }
    Ok(position - 1)
}

/// Resolves the last column of a record that holds at least one field.
fn last_column(width: usize) -> Result<usize, Error> {
    if width == 0 {
        return Err(Error::OutOfRange {
            position: 1,
            width: 0,
        });
    }
    Ok(width - 1)
}

/// Resolves a range endpoint, using the default when it was left open.
fn column_of(endpoint: &Endpoint, header: &Fields, default: usize) -> Result<usize, Error> {
    let width = header.len();
    match endpoint {
        Endpoint::Open => Ok(default),
        Endpoint::Position(position) => Ok(column(*position, width)? + 1),
        Endpoint::Last => Ok(last_column(width)? + 1),
        Endpoint::Name(name) => Ok(lookup(name, header)? + 1),
    }
}

/// Resolves a header name to the first column that carries it.
fn lookup(name: &str, header: &Fields) -> Result<usize, Error> {
    header
        .iter()
        .position(|field| field == name.as_bytes())
        .ok_or_else(|| Error::Missing {
            name: name.to_owned(),
        })
}

/// Appends one projected entry, enforcing the entry quota before growing.
fn push_slot(slots: &mut Vec<Option<usize>>, slot: Option<usize>) -> Result<(), Error> {
    if slots.len() >= MAX_PROJECTED_ENTRIES {
        return Err(Error::TooManyEntries {
            limit: MAX_PROJECTED_ENTRIES,
        });
    }
    slots.push(slot);
    Ok(())
}

/// Error produced by the select command.
#[derive(Debug)]
pub enum Error {
    /// The reader failed.
    Read(ReaderError),
    /// The writer failed.
    Write(WriterError),
    /// The input holds no records, so there is no first record to resolve against.
    EmptyInput,
    /// A record's width differs from the first record's width.
    WidthMismatch { expected: usize, found: usize },
    /// A column position is past the width of the first record.
    OutOfRange { position: usize, width: usize },
    /// The selection names column zero.
    ZeroPosition,
    /// A number in the selection does not fit in a machine word.
    NumberOverflow,
    /// The selection is longer than the quota allows.
    TooLong { limit: usize },
    /// No column of the first record carries the name.
    Missing { name: String },
    /// A name was selected but there is no header to resolve it against.
    HeaderlessName,
    /// The selection projects more entries than the limit allows.
    TooManyEntries { limit: usize },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Read(err) => write!(f, "{err}"),
            Error::Write(err) => write!(f, "{err}"),
            Error::EmptyInput => write!(f, "Input is empty."),
            Error::WidthMismatch { expected, found } => write!(
                f,
                "CSV error: a record holds {found} fields where the first holds {expected}"
            ),
            Error::OutOfRange { position, width } => write!(
                f,
                "select: column {position} is not in a record of {width} columns"
            ),
            Error::ZeroPosition => {
                write!(f, "select: 0 is not a column position; positions start at 1")
            }
            Error::NumberOverflow => {
                write!(f, "select: a number in the selection leaves the number type")
            }
            Error::TooLong { limit } => {
                write!(f, "select: the selection is longer than {limit} bytes")
            }
            Error::Missing { name } => write!(f, "select: no column is named {name}"),
            Error::HeaderlessName => write!(f, "select: a column name needs a header record"),
            Error::TooManyEntries { limit } => {
                write!(f, "select: the selection projects more than {limit} entries")
            }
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

/// Writes the projected records of the input.
///
/// The selection is resolved against the first record, which is written at once:
/// it is the header, or the first data record when no_headers is set. Every later
/// record must be as wide as the first one. Records are written as they are read,
/// so a failure late in a stream keeps the complete records already written.
pub fn run<R, W>(
    reader: &mut R,
    writer: &mut CsvWriter<W>,
    no_headers: bool,
    selection: &Selection,
) -> Result<(), Error>
where
    R: RecordReader + ?Sized,
    W: std::io::Write,
{
    let mut fields = Fields::new();
    let width = match reader.read_record(&mut fields)? {
        Some(width) => width,
        None => return Err(Error::EmptyInput),
    };
    let projection = selection.resolve(&fields, no_headers)?;
    // The first record is written either way: it is the header, or the first
    // record of the data.
    writer.write_fields(projection.fields(&fields))?;
    loop {
        let found = match reader.read_record(&mut fields)? {
            Some(found) => found,
            None => return Ok(()),
        };
        if found != width {
            return Err(Error::WidthMismatch {
                expected: width,
                found,
            });
        }
        writer.write_fields(projection.fields(&fields))?;
    }
}

#[cfg(test)]
mod tests {
    use super::{run, Error, ParseError, Selection, EMPTY_SELECTION, UNSUPPORTED_SELECTOR};
    use crate::reader::{
        CsvReader, Fields, RecordReader, MAX_PROJECTED_ENTRIES, MAX_SELECTOR_BYTES,
    };
    use crate::writer::CsvWriter;
    use std::io::Cursor;

    fn select(text: &str, input: &[u8], no_headers: bool) -> Result<Vec<u8>, Error> {
        let selection = Selection::parse(text).expect("the selection parses");
        let mut reader = CsvReader::new(Cursor::new(input.to_vec()));
        let mut out = Vec::new();
        {
            let mut writer = CsvWriter::new(&mut out);
            run(&mut reader, &mut writer, no_headers, &selection)?;
            writer.flush().expect("flush succeeds");
        }
        Ok(out)
    }

    fn selected(text: &str, input: &[u8], no_headers: bool) -> String {
        String::from_utf8(select(text, input, no_headers).expect("select succeeds"))
            .expect("output is text")
    }

    fn projected_len(text: &str, input: &[u8]) -> Result<usize, Error> {
        let selection = Selection::parse(text).expect("the selection parses");
        let mut reader = CsvReader::new(Cursor::new(input.to_vec()));
        let mut fields = Fields::new();
        assert!(reader
            .read_record(&mut fields)
            .expect("read succeeds")
            .is_some());
        Ok(selection.resolve(&fields, false)?.fields(&fields).count())
    }

    #[test]
    fn selects_positions_names_and_the_last_column() {
        let input = b"name,age,city\nada,36,paris\ngrace,45,london\n";
        assert_eq!(
            selected("1,3", input, false),
            "name,city\nada,paris\ngrace,london\n"
        );
        assert_eq!(selected("city", input, false), "city\nparis\nlondon\n");
        assert_eq!(selected("_", input, false), "city\nparis\nlondon\n");
        assert_eq!(
            selected("3,1,3", input, false),
            "city,name,city\nparis,ada,paris\nlondon,grace,london\n"
        );
    }

    #[test]
    fn selects_forward_reverse_and_open_ranges() {
        let input = b"a,b,c,d\n1,2,3,4\n";
        assert_eq!(selected("2-3", input, false), "b,c\n2,3\n");
        assert_eq!(selected("3-1", input, false), "c,b,a\n3,2,1\n");
        assert_eq!(selected("3-", input, false), "c,d\n3,4\n");
        assert_eq!(selected("-2", input, false), "a,b\n1,2\n");
        assert_eq!(selected("2-_", input, false), "b,c,d\n2,3,4\n");
        assert_eq!(selected("c-a", input, false), "c,b,a\n3,2,1\n");
    }

    #[test]
    fn complements_in_input_order() {
        let input = b"a,b,c,d\n1,2,3,4\n";
        assert_eq!(selected("!2", input, false), "a,c,d\n1,3,4\n");
        assert_eq!(selected("!3-1", input, false), "d\n4\n");
        assert_eq!(selected("!3,1,3", input, false), "b,d\n2,4\n");
    }

    #[test]
    fn an_empty_complement_keeps_one_empty_field() {
        let input = b"a,b\n1,2\n";
        assert_eq!(select("!1-", input, false).expect("succeeds"), b"\"\"\n\"\"\n".to_vec());
    }

    #[test]
    fn resolves_duplicate_names_to_the_first_column() {
        let input = b"x,y,x\n1,2,3\n";
        assert_eq!(selected("x", input, false), "x\n1\n");
        assert_eq!(selected("3", input, false), "x\n3\n");
    }

    #[test]
    fn projects_positions_without_headers() {
        let input = b"1,2\n3,4\n";
        assert_eq!(selected("2", input, true), "2\n4\n");
        assert_eq!(selected("2-1", input, true), "2,1\n4,3\n");
        assert!(matches!(
            select("name", input, true),
            Err(Error::HeaderlessName)
        ));
        assert!(matches!(
            select("1-name", input, true),
            Err(Error::HeaderlessName)
        ));
        assert!(matches!(
            select("name", input, false),
            Err(Error::Missing { .. })
        ));
    }

    #[test]
    fn rejects_columns_past_the_width() {
        let input = b"a,b\n1,2\n";
        assert!(matches!(
            select("3", input, false),
            Err(Error::OutOfRange {
                position: 3,
                width: 2
            })
        ));
        assert!(matches!(
            select("1-3", input, false),
            Err(Error::OutOfRange { .. })
        ));
        assert!(matches!(
            select("nope", input, false),
            Err(Error::Missing { .. })
        ));
    }

    #[test]
    fn rejects_empty_input() {
        assert!(matches!(select("1", b"", false), Err(Error::EmptyInput)));
        assert_eq!(
            select("1", b"", false).err().map(|err| err.to_string()),
            Some("Input is empty.".to_owned())
        );
    }

    #[test]
    fn checks_record_widths_after_the_header() {
        match select("1", b"a,b\n1,2\n3,4,5\n", false) {
            Err(Error::WidthMismatch { expected, found }) => {
                assert_eq!(expected, 2);
                assert_eq!(found, 3);
            }
            other => panic!("expected a width mismatch, got {other:?}"),
        }
    }

    #[test]
    fn keeps_the_output_written_before_a_late_failure() {
        let selection = Selection::parse("1").expect("the selection parses");
        let mut reader = CsvReader::new(Cursor::new(b"a,b\n1,2\n3,4\n5\"6,7\n".to_vec()));
        let mut out = Vec::new();
        {
            let mut writer = CsvWriter::new(&mut out);
            assert!(run(&mut reader, &mut writer, false, &selection).is_err());
        }
        assert_eq!(out, b"a\n1\n3\n".to_vec());
    }

    #[test]
    fn enforces_the_projected_entry_limit() {
        let mut text = String::from("1");
        for _ in 1..MAX_PROJECTED_ENTRIES {
            text.push_str(",1");
        }
        assert_eq!(
            projected_len(&text, b"a,b\n").expect("fits"),
            MAX_PROJECTED_ENTRIES
        );
        text.push_str(",1");
        assert!(matches!(
            projected_len(&text, b"a,b\n"),
            Err(Error::TooManyEntries {
                limit: MAX_PROJECTED_ENTRIES
            })
        ));
    }

    #[test]
    fn parses_every_selector_form() {
        assert!(Selection::parse("1").is_ok());
        assert!(Selection::parse("1,2-3,_").is_ok());
        assert!(Selection::parse("!1").is_ok());
        assert!(Selection::parse("2-").is_ok());
        assert!(Selection::parse("-2").is_ok());
        assert!(Selection::parse("first name").is_ok());
    }

    #[test]
    fn rejects_an_empty_selection() {
        for text in ["", "!"] {
            assert!(
                matches!(
                    Selection::parse(text),
                    Err(ParseError::Grammar(EMPTY_SELECTION))
                ),
                "selection {text:?} should be empty"
            );
        }
    }

    #[test]
    fn rejects_unsupported_selector_grammar() {
        for text in [
            "1,",
            ",1",
            "-",
            "1-2-3",
            "\"quoted\"",
            "/regex/",
            "name[2]",
            "!1,2!",
            "na\u{00ef}ve",
            "a'b",
        ] {
            assert!(
                matches!(
                    Selection::parse(text),
                    Err(ParseError::Grammar(UNSUPPORTED_SELECTOR))
                ),
                "selector {text:?} should be malformed"
            );
        }
    }

    #[test]
    fn rejects_zero_and_numbers_that_leave_the_type() {
        for text in ["0", "0-2", "2-0", "00"] {
            assert!(
                matches!(
                    Selection::parse(text),
                    Err(ParseError::Semantic(Error::ZeroPosition))
                ),
                "selector {text:?} should name column zero"
            );
        }
        for text in ["99999999999999999999999999", "1-99999999999999999999999999"] {
            assert!(
                matches!(
                    Selection::parse(text),
                    Err(ParseError::Semantic(Error::NumberOverflow))
                ),
                "selector {text:?} should leave the number type"
            );
        }
    }

    #[test]
    fn rejects_an_oversized_selector() {
        let wide = format!("{}1", "1,".repeat(8 * 1024));
        for text in ["1".repeat(16 * 1024 + 1), wide] {
            assert!(matches!(
                Selection::parse(&text),
                Err(ParseError::Semantic(Error::TooLong {
                    limit: MAX_SELECTOR_BYTES
                }))
            ));
        }
    }

    #[test]
    fn spells_each_semantic_failure_as_the_contract_does() {
        assert_eq!(
            Error::ZeroPosition.to_string(),
            "select: 0 is not a column position; positions start at 1"
        );
        assert_eq!(
            Error::NumberOverflow.to_string(),
            "select: a number in the selection leaves the number type"
        );
        assert_eq!(
            Error::TooLong {
                limit: MAX_SELECTOR_BYTES
            }
            .to_string(),
            "select: the selection is longer than 16384 bytes"
        );
        assert_eq!(
            Error::HeaderlessName.to_string(),
            "select: a column name needs a header record"
        );
        assert_eq!(
            Error::TooManyEntries {
                limit: MAX_PROJECTED_ENTRIES
            }
            .to_string(),
            "select: the selection projects more than 4096 entries"
        );
        assert_eq!(
            select("9", b"a,b\n", false)
                .expect_err("out of range")
                .to_string(),
            "select: column 9 is not in a record of 2 columns"
        );
        assert_eq!(
            select("nope", b"a,b\n", false)
                .expect_err("missing name")
                .to_string(),
            "select: no column is named nope"
        );
        assert_eq!(
            select("1", b"a,b\n1,2,3\n", false)
                .expect_err("width")
                .to_string(),
            "CSV error: a record holds 3 fields where the first holds 2"
        );
    }
}
