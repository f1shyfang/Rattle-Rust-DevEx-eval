//! JQL query grammar for the bounded jql rewrite.
//!
//! A query is a nonempty comma-separated group of paths. Every path is read
//! from the unchanged root of the document, so a group is an ordered list of
//! independent selections rather than a pipeline.
//!
//! ```text
//! query := path ( "," path )*                    one or more paths
//! path  := step+                                 one or more steps
//! step  := string                 quoted object key, decoded by the shared
//!                                 JSON string decoder
//!        | "[" indices "]"        zero-based decimal index list
//!        | "[" [start] ":" [end] "]"   inclusive range, either end optional
//! ```
//!
//! The grammar is deliberately small and fully checked: indices are decimal
//! `usize` values with no sign, no fraction and no overflow; there are no
//! filters, lenses or pipes. Six ASCII whitespace bytes are admitted around
//! every token (the four JSON bytes plus vertical tab and form feed).
//!
//! Two explicit ceilings bound the work a query can ask for before any document
//! is touched: [`MAX_QUERY_BYTES`] caps the text, and [`MAX_QUERY_UNITS`] caps
//! the aggregate step and index count. Both are counted as the query is parsed,
//! before any vector grows.

use crate::json_string::{decode_string, Text};

/// Largest query text, in bytes, that the parser accepts.
pub const MAX_QUERY_BYTES: usize = 16 * 1024;

/// Largest aggregate step and written index count one query may use.
///
/// Every step costs one unit and every written index list entry costs one more;
/// a range endpoint belongs to its step. Both are charged before the vectors
/// that hold them grow.
pub const MAX_QUERY_UNITS: usize = 1024;

/// The six ASCII whitespace bytes admitted around query tokens.
pub const QUERY_WHITESPACE: [u8; 6] = [b' ', b'\t', b'\n', 0x0b, 0x0c, b'\r'];

/// One chained step of a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step<'q> {
    /// A quoted object key, decoded like a JSON string.
    Key(Text<'q>),
    /// One or more zero-based indices, in the order written.
    Indices(Vec<usize>),
    /// An inclusive range; a missing endpoint defaults to the array's first or
    /// last item, and a descending pair reverses the result.
    Range {
        start: Option<usize>,
        end: Option<usize>,
    },
}

impl Step<'_> {
    /// How many query units this step consumed while parsing.
    #[allow(dead_code)]
    pub fn units(&self) -> usize {
        match self {
            Step::Key(_) => 1,
            Step::Indices(indices) => 1 + indices.len(),
            Step::Range { .. } => 1,
        }
    }
}

/// One path: a chain of steps applied to the root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Path<'q> {
    pub steps: Vec<Step<'q>>,
}

/// A parsed query: at least one path, each with at least one step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query<'q> {
    pub paths: Vec<Path<'q>>,
}

impl Query<'_> {
    /// Aggregate steps and indices the parsed query accounts for.
    #[allow(dead_code)]
    pub fn unit_count(&self) -> usize {
        self.paths
            .iter()
            .map(|path| path.steps.iter().map(Step::units).sum::<usize>())
            .sum()
    }
}

/// Why a query could not be parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryErrorKind {
    /// The query was empty: no bytes at all.
    Empty,
    /// The bytes do not form an admitted query.
    Syntax,
    /// The query exceeded [`MAX_QUERY_BYTES`].
    TooLong,
    /// The query exceeded [`MAX_QUERY_UNITS`] steps and indices.
    TooManyUnits,
}

impl QueryErrorKind {
    /// Stable, machine-readable identifier for this failure.
    #[allow(dead_code)]
    pub fn code(self) -> &'static str {
        match self {
            QueryErrorKind::Empty => "query.empty",
            QueryErrorKind::Syntax => "query.syntax",
            QueryErrorKind::TooLong => "limit.query",
            QueryErrorKind::TooManyUnits => "limit.query_units",
        }
    }
}

/// A parse failure with the byte offset that produced it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryError {
    pub kind: QueryErrorKind,
    pub offset: usize,
}

impl QueryError {
    fn at(kind: QueryErrorKind, offset: usize) -> Self {
        Self { kind, offset }
    }

    /// Stable, machine-readable identifier for this failure.
    #[allow(dead_code)]
    pub fn code(&self) -> &'static str {
        self.kind.code()
    }

    /// The runtime wording for this failure.
    ///
    /// Syntax failures echo the query they were given byte for byte, which is the
    /// original tool's diagnostic, and a blank query is one of them; the empty
    /// query and the two limits keep wording of their own so a limit can never be
    /// mistaken for a malformed query.
    pub fn describe(&self, query: &str) -> String {
        match self.kind {
            QueryErrorKind::Empty => "Query is empty".to_string(),
            QueryErrorKind::Syntax => format!("Unable to parse input {query}"),
            QueryErrorKind::TooLong => too_long_message(),
            QueryErrorKind::TooManyUnits => too_many_units_message(),
        }
    }
}

/// The wording for a query that exceeds [`MAX_QUERY_BYTES`].
pub fn too_long_message() -> String {
    format!("Query is longer than {MAX_QUERY_BYTES} bytes")
}

/// The wording for a query that exceeds [`MAX_QUERY_UNITS`].
pub fn too_many_units_message() -> String {
    format!("Query has more than {MAX_QUERY_UNITS} steps and indices")
}

/// Parse a complete query.
///
/// An empty argument is [`QueryErrorKind::Empty`]. A nonempty argument that holds
/// nothing but admitted whitespace is a syntax failure instead: the original tool
/// echoes the bytes it was given, so the diagnostic keeps them exactly.
pub fn parse(query: &str) -> Result<Query<'_>, QueryError> {
    if query.is_empty() {
        return Err(QueryError::at(QueryErrorKind::Empty, 0));
    }
    let mut parser = Parser::new(query.as_bytes())?;
    parser.skip_whitespace();
    if parser.peek().is_none() {
        return Err(QueryError::at(QueryErrorKind::Syntax, parser.pos));
    }
    let mut paths = Vec::new();
    loop {
        paths.push(parser.path()?);
        parser.skip_whitespace();
        match parser.peek() {
            None => break,
            Some(b',') => {
                parser.advance(1)?;
                parser.skip_whitespace();
                if parser.peek().is_none() {
                    // A trailing comma leaves an empty path.
                    return Err(QueryError::at(QueryErrorKind::Syntax, parser.pos));
                }
            }
            Some(_) => return Err(QueryError::at(QueryErrorKind::Syntax, parser.pos)),
        }
    }
    Ok(Query { paths })
}

/// A single-pass parser over one query's bytes.
struct Parser<'q> {
    bytes: &'q [u8],
    pos: usize,
    units: usize,
}

impl<'q> Parser<'q> {
    fn new(bytes: &'q [u8]) -> Result<Self, QueryError> {
        if bytes.len() > MAX_QUERY_BYTES {
            return Err(QueryError::at(QueryErrorKind::TooLong, MAX_QUERY_BYTES));
        }
        Ok(Self {
            bytes,
            pos: 0,
            units: 0,
        })
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    /// Advance by `count`, refusing to wrap or to pass the end.
    fn advance(&mut self, count: usize) -> Result<(), QueryError> {
        match self.pos.checked_add(count) {
            Some(next) if next <= self.bytes.len() => {
                self.pos = next;
                Ok(())
            }
            _ => Err(QueryError::at(QueryErrorKind::Syntax, self.pos)),
        }
    }

    fn skip_whitespace(&mut self) {
        while let Some(byte) = self.peek() {
            if QUERY_WHITESPACE.contains(&byte) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect(&mut self, wanted: u8) -> Result<(), QueryError> {
        match self.peek() {
            Some(byte) if byte == wanted => self.advance(1),
            _ => Err(QueryError::at(QueryErrorKind::Syntax, self.pos)),
        }
    }

    /// Count one query unit against [`MAX_QUERY_UNITS`] before recording it.
    fn unit(&mut self, offset: usize) -> Result<(), QueryError> {
        match self.units.checked_add(1) {
            Some(units) if units <= MAX_QUERY_UNITS => {
                self.units = units;
                Ok(())
            }
            _ => Err(QueryError::at(QueryErrorKind::TooManyUnits, offset)),
        }
    }

    /// Parse one path: a run of steps, and never an empty one.
    fn path(&mut self) -> Result<Path<'q>, QueryError> {
        let mut steps = Vec::new();
        loop {
            self.skip_whitespace();
            match self.peek() {
                Some(b'"') => steps.push(self.key()?),
                Some(b'[') => steps.push(self.bracket()?),
                _ => break,
            }
        }
        if steps.is_empty() {
            return Err(QueryError::at(QueryErrorKind::Syntax, self.pos));
        }
        Ok(Path { steps })
    }

    /// Parse a quoted key through the shared JSON string decoder.
    fn key(&mut self) -> Result<Step<'q>, QueryError> {
        let at = self.pos;
        self.advance(1)?;
        let (text, end) = match decode_string(self.bytes, self.pos) {
            Ok(decoded) => decoded,
            Err(error) => return Err(QueryError::at(QueryErrorKind::Syntax, error.offset)),
        };
        self.pos = end;
        self.unit(at)?;
        Ok(Step::Key(text))
    }

    /// Parse a bracket step: an index list or a range.
    ///
    /// Every written index list entry is charged before the list grows, and the
    /// step itself is charged once. A range endpoint is part of its step, so it
    /// is charged nothing beyond that: `[0]` costs two units and `[0:1]` costs
    /// one, whichever endpoint form is written.
    fn bracket(&mut self) -> Result<Step<'q>, QueryError> {
        let at = self.pos;
        self.advance(1)?;
        self.skip_whitespace();
        if self.peek() == Some(b':') {
            self.advance(1)?;
            self.skip_whitespace();
            let end = self.endpoint()?;
            self.skip_whitespace();
            self.expect(b']')?;
            self.unit(at)?;
            return Ok(Step::Range { start: None, end });
        }
        let first_at = self.pos;
        let first = self.usize_literal()?;
        self.skip_whitespace();
        match self.peek() {
            Some(b']') => {
                self.advance(1)?;
                self.unit(first_at)?;
                self.unit(at)?;
                Ok(Step::Indices(vec![first]))
            }
            Some(b':') => {
                self.advance(1)?;
                self.skip_whitespace();
                let end = self.endpoint()?;
                self.skip_whitespace();
                self.expect(b']')?;
                self.unit(at)?;
                Ok(Step::Range {
                    start: Some(first),
                    end,
                })
            }
            Some(b',') => {
                self.unit(first_at)?;
                let mut indices = vec![first];
                loop {
                    self.advance(1)?;
                    self.skip_whitespace();
                    indices.push(self.index()?);
                    self.skip_whitespace();
                    match self.peek() {
                        Some(b',') => continue,
                        Some(b']') => {
                            self.advance(1)?;
                            break;
                        }
                        _ => return Err(QueryError::at(QueryErrorKind::Syntax, self.pos)),
                    }
                }
                self.unit(at)?;
                Ok(Step::Indices(indices))
            }
            _ => Err(QueryError::at(QueryErrorKind::Syntax, self.pos)),
        }
    }

    /// Parse one index of a list and count it as a unit.
    fn index(&mut self) -> Result<usize, QueryError> {
        let at = self.pos;
        let index = self.usize_literal()?;
        self.unit(at)?;
        Ok(index)
    }

    /// Parse an optional range endpoint: a decimal index when one is written,
    /// `None` when the next byte already ends the endpoint slot.
    fn endpoint(&mut self) -> Result<Option<usize>, QueryError> {
        match self.peek() {
            Some(b'0'..=b'9') => Ok(Some(self.usize_literal()?)),
            _ => Ok(None),
        }
    }

    /// Parse an unsigned decimal literal, refusing a sign, a fraction and any
    /// magnitude that does not fit a `usize`.
    fn usize_literal(&mut self) -> Result<usize, QueryError> {
        let at = self.pos;
        let mut value: usize = 0;
        let mut digits = 0;
        while let Some(byte @ b'0'..=b'9') = self.peek() {
            let digit = usize::from(byte - b'0');
            value = match value.checked_mul(10).and_then(|value| value.checked_add(digit)) {
                Some(value) => value,
                None => return Err(QueryError::at(QueryErrorKind::Syntax, at)),
            };
            self.advance(1)?;
            digits += 1;
        }
        if digits == 0 {
            return Err(QueryError::at(QueryErrorKind::Syntax, at));
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(query: &str) -> Vec<String> {
        let parsed = parse(query).expect("query should parse");
        parsed
            .paths
            .iter()
            .map(|path| {
                path.steps
                    .iter()
                    .map(|step| match step {
                        Step::Key(text) => format!("key({text})"),
                        Step::Indices(indices) => format!("indices{indices:?}"),
                        Step::Range { start, end } => format!("range{start:?}:{end:?}"),
                    })
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .collect()
    }

    fn code_of(query: &str) -> &'static str {
        parse(query).unwrap_err().code()
    }

    #[test]
    fn ceilings_and_whitespace_are_pinned() {
        assert_eq!(MAX_QUERY_BYTES, 16 * 1024);
        assert_eq!(MAX_QUERY_UNITS, 1024);
        assert_eq!(
            QUERY_WHITESPACE,
            [b' ', b'\t', b'\n', 0x0b, 0x0c, b'\r'],
            "the six admitted ASCII whitespace bytes"
        );
        assert_eq!(QUERY_WHITESPACE.len(), 6);
    }

    #[test]
    fn parses_keys_indices_and_ranges() {
        assert_eq!(keys(r#""a""#), vec!["key(a)"]);
        assert_eq!(keys(r#""a""b""#), vec!["key(a)/key(b)"]);
        assert_eq!(keys(r#""a"[0]"#), vec!["key(a)/indices[0]"]);
        assert_eq!(keys(r#""a"[0,2,2]"#), vec!["key(a)/indices[0, 2, 2]"]);
        assert_eq!(keys(r#""a"[2:0]"#), vec!["key(a)/rangeSome(2):Some(0)"]);
        assert_eq!(keys(r#""a"[:2]"#), vec!["key(a)/rangeNone:Some(2)"]);
        assert_eq!(keys(r#""a"[2:]"#), vec!["key(a)/rangeSome(2):None"]);
        assert_eq!(keys(r#""a"[:]"#), vec!["key(a)/rangeNone:None"]);
        assert_eq!(keys(r#""a","b"[1]"#), vec!["key(a)", "key(b)/indices[1]"]);
        assert_eq!(keys(r#"[0]"#), vec!["indices[0]"]);
        assert_eq!(keys(r#" "a" , "b" "#), vec!["key(a)", "key(b)"]);
    }

    #[test]
    fn every_admitted_whitespace_byte_is_ignored() {
        // Around the key, inside the brackets, around the comma and the colon.
        let query = "\u{20}\t\n\u{0b}\u{0c}\r\"a\"\u{20}[\t0\u{0b},\u{0c}1\n]\r,\n\"b\"\u{20}[ : \u{20}1 \t]\u{20}";
        assert_eq!(
            keys(query),
            vec!["key(a)/indices[0, 1]", "key(b)/rangeNone:Some(1)"]
        );
    }

    #[test]
    fn a_byte_outside_the_six_is_not_whitespace() {
        assert_eq!(code_of("\"a\"\u{0000}"), "query.syntax");
        assert_eq!(code_of("\u{00a0}\"a\""), "query.syntax");
    }

    #[test]
    fn keys_share_the_json_string_decoder() {
        assert_eq!(keys(r#""\u0061""#), vec!["key(a)"]);
        assert_eq!(keys(r#""a\nb""#), vec!["key(a\nb)"]);
        assert_eq!(keys(r#""\ud83d\ude00""#), vec!["key(\u{1f600})"]);
        // Decoded text, not the literal spelling: an escaped key still chains.
        assert_eq!(keys(r#""\u0061""\u0062""#), vec!["key(a)/key(b)"]);
        // Decoder failures surface as query syntax failures at their offset.
        let error = parse(r#""a\"#).unwrap_err();
        assert_eq!(error.kind, QueryErrorKind::Syntax);
        assert_eq!(error.offset, 3);
        assert_eq!(code_of(r#""\ud83d""#), "query.syntax");
    }

    #[test]
    fn rejects_empty_groups_and_malformed_syntax() {
        for query in [
            ",",
            "\"a\",",
            ",a",
            "\"a\",,\"b\"",
            "[]",
            "[,]",
            "[0,]",
            "[,0]",
            "[0",
            "[0:",
            "[:",
            "[0:1",
            "[0:1:2]",
            "[-1]",
            "[+1]",
            "[1.0]",
            "[1e2]",
            "[\"a\"]",
            "\"a\"x",
            "\"a\"x\"b\"",
            "x",
            "'a'",
            "[0] [1] x",
            "\"a\"[0]x",
        ] {
            let error = parse(query).unwrap_err();
            assert_eq!(
                error.code(),
                "query.syntax",
                "{query:?} produced {}",
                error.code()
            );
        }
    }

    #[test]
    fn out_of_range_indices_are_rejected_before_any_selection() {
        assert_eq!(code_of("[18446744073709551616]"), "query.syntax");
        assert_eq!(code_of("[99999999999999999999999999999999]"), "query.syntax");
        // The largest usize the platform admits still parses.
        let largest = usize::MAX.to_string();
        assert_eq!(
            keys(&format!("[{largest}]")),
            vec![format!("indices[{largest}]")]
        );
        assert_eq!(code_of("[18446744073709551616:]"), "query.syntax");
    }

    #[test]
    fn query_length_is_capped_before_parsing() {
        let at_cap = format!("\"{}\"", "a".repeat(MAX_QUERY_BYTES - 2));
        assert_eq!(at_cap.len(), MAX_QUERY_BYTES);
        assert_eq!(keys(&at_cap).len(), 1);

        let over = format!("\"{}\"", "a".repeat(MAX_QUERY_BYTES - 1));
        assert_eq!(over.len(), MAX_QUERY_BYTES + 1);
        let error = parse(&over).unwrap_err();
        assert_eq!(error.kind, QueryErrorKind::TooLong);
        assert_eq!(error.offset, MAX_QUERY_BYTES);
        assert_eq!(error.describe(""), too_long_message());
    }

    #[test]
    fn units_are_capped_with_explicit_accounting() {
        let at_cap = "\"a\"".repeat(MAX_QUERY_UNITS);
        let parsed = parse(&at_cap).expect("1024 steps fit");
        assert_eq!(parsed.unit_count(), MAX_QUERY_UNITS);
        assert_eq!(parsed.paths.len(), 1);
        assert_eq!(parsed.paths[0].steps.len(), MAX_QUERY_UNITS);

        let over = "\"a\"".repeat(MAX_QUERY_UNITS + 1);
        assert_eq!(over.len(), 3 * (MAX_QUERY_UNITS + 1));
        let error = parse(&over).unwrap_err();
        assert_eq!(error.kind, QueryErrorKind::TooManyUnits);
        assert_eq!(error.describe(""), too_many_units_message());

        // Indices count too, not just steps: one bracket step plus 1024 indices.
        let indices = format!("[{}0]", "0,".repeat(MAX_QUERY_UNITS - 1));
        assert_eq!(parse(&indices).unwrap_err().kind, QueryErrorKind::TooManyUnits);
        let indices_at_cap = format!("[{}0]", "0,".repeat(MAX_QUERY_UNITS - 2));
        let parsed = parse(&indices_at_cap).expect("1024 units fit");
        assert_eq!(parsed.unit_count(), MAX_QUERY_UNITS);
    }

    #[test]
    fn unit_accounting_is_exact() {
        // A step costs one unit, each written index list entry costs one more,
        // and a range endpoint belongs to its step.
        for (query, units) in [
            (r#""a""#, 1),
            (r#""a""b""#, 2),
            ("[0]", 2),
            ("[0,2]", 3),
            ("[0,2,2]", 4),
            ("[0:2]", 1),
            ("[:2]", 1),
            ("[2:]", 1),
            ("[:]", 1),
            (r#""a"[0:1][0]"b""#, 5),
        ] {
            let parsed = parse(query).expect("query should parse");
            assert_eq!(parsed.unit_count(), units, "{query}");
        }

        // 1 024 range paths fit exactly, and one more does not.
        let paths = vec!["[0:1]"; MAX_QUERY_UNITS].join(",");
        let parsed = parse(&paths).expect("1 024 range paths fit");
        assert_eq!(parsed.unit_count(), MAX_QUERY_UNITS);
        let over = vec!["[0:1]"; MAX_QUERY_UNITS + 1].join(",");
        assert_eq!(
            parse(&over).unwrap_err().kind,
            QueryErrorKind::TooManyUnits
        );
    }

    #[test]
    fn empty_and_blank_queries_keep_their_own_wording() {
        // Only the empty argument is "empty".
        assert_eq!(parse("").unwrap_err().describe(""), "Query is empty");
        assert_eq!(parse("").unwrap_err().code(), "query.empty");

        // A blank one is a syntax failure that echoes its own bytes, all of them.
        for blank in [" ", "\t", "\n", "  \n", " \t\n\u{0b}\u{0c}\r ", "\u{0c}"] {
            let error = parse(blank).unwrap_err();
            assert_eq!(error.kind, QueryErrorKind::Syntax, "{blank:?}");
            assert_eq!(error.code(), "query.syntax", "{blank:?}");
            assert_eq!(
                error.describe(blank),
                format!("Unable to parse input {blank}"),
                "{blank:?}"
            );
        }

        assert_eq!(
            parse("\"a\"x").unwrap_err().describe("\"a\"x"),
            "Unable to parse input \"a\"x"
        );
        assert_eq!(parse("[").unwrap_err().offset, 1);
    }
}
