//! Native strict JSON parsing for the bounded jql crate.
//!
//! The parser is a single pass over a validated byte slice with an explicit
//! cursor: every read is bounds-checked, every advance is checked, and every
//! accepted value is proven to consume at least one byte. It builds a tree that
//! borrows the source wherever an escape-free string or a number literal lets it
//! (`Cow`), so ownership stays inside the parsed document and a caller can
//! address source ranges through the stable offsets recorded on [`Prefix`].
//!
//! Scope is the admitted model only, and the boundaries are pinned:
//!
//! | Construct | Accepted | Rejected |
//! | --- | --- | --- |
//! | integers | `-i64..=u64` | `-0`, out-of-range magnitude |
//! | numbers | integer literals only | `01`, `.5`, `1.`, `1e` (malformed) and every fraction or exponent (unsupported) |
//! | strings | escapes, paired surrogates | raw controls, lone surrogates |
//! | input | 16 MiB, 250_000 nodes, 64 value levels | anything larger |
//!
//! The admitted number model is integers only. A fraction or an exponent is a
//! well-formed JSON number but not an admitted one, so `1.0`, `1e0`, `-0.0` and
//! `1e999` are all rejected: the model never holds a float, even when the value
//! is finite or mathematically an integer.
//!
//! Deterministic diagnostics are [`ErrorKind`] values with a stable [`code`].
//! Every unsupported number - a fraction or exponent, `-0`, or an out-of-range
//! integer - is reported only after its complete token has been lexed, and only
//! once the token's own syntax has been accepted, so malformed number syntax
//! keeps the generic malformed diagnostics and the two families never blur. The
//! token's boundary is part of its syntax: a byte that could have continued the
//! token, such as the second dot of `9.5.2`, makes it malformed rather than
//! unsupported.

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};

use crate::json_string::{decode_string, StringError, StringErrorKind};

pub use crate::json_string::Text;

/// Largest input the parser accepts, checked before any tree growth.
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;

/// Largest number of parsed nodes, duplicate object values included.
pub const MAX_NODES: usize = 250_000;

/// Largest value nesting depth: the root value sits at level 1 and every child
/// value, scalar or container, is one level deeper.
pub const MAX_NESTING: usize = 64;

/// The only bytes JSON allows as insignificant whitespace between tokens.
pub const JSON_WHITESPACE: [u8; 4] = [b' ', b'\t', b'\n', b'\r'];

/// Resource ceilings for one parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Input length ceiling; checked before the tree allocates.
    pub max_input: usize,
    /// Node ceiling; every parsed value counts, duplicate object values too.
    pub max_nodes: usize,
    /// Value nesting ceiling: the root value is level 1, and the child of a
    /// value at level `n` is level `n + 1`, whatever kind either one is.
    pub max_nesting: usize,
}

impl Limits {
    /// The pinned production ceilings.
    pub const DEFAULT: Limits = Limits {
        max_input: MAX_INPUT_BYTES,
        max_nodes: MAX_NODES,
        max_nesting: MAX_NESTING,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Limits::DEFAULT
    }
}

/// A parsed number: an exact integer, never a float.
///
/// The admitted model holds integers only, so every fraction and exponent is
/// refused at parse time and no `f64` ever reaches a value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Num {
    /// Non-negative integer, exact to `u64::MAX`.
    U64(u64),
    /// Negative integer, exact down to `i64::MIN`.
    I64(i64),
}

/// A number plus the exact source literal it was lexed from.
///
/// The literal is authoritative for rendering, so `18446744073709551615` and
/// `-9223372036854775808` round-trip byte for byte; [`Number::num`] carries the
/// exact integer value for later stages.
/// Equality includes the literal: compare [`Number::num`] for numeric equality.
#[derive(Clone, Debug, PartialEq)]
pub struct Number<'a> {
    pub num: Num,
    pub literal: Text<'a>,
}

impl<'a> Number<'a> {
    /// The value as a `u64`, when it is a non-negative integer literal.
    pub fn as_u64(&self) -> Option<u64> {
        match self.num {
            Num::U64(value) => Some(value),
            _ => None,
        }
    }

    /// The value as an `i64`, when it is a negative integer literal.
    pub fn as_i64(&self) -> Option<i64> {
        match self.num {
            Num::I64(value) => Some(value),
            _ => None,
        }
    }

    /// The exact source text of this number.
    pub fn literal(&self) -> &str {
        self.literal.as_ref()
    }
}

/// An object's entries in decoded key order, duplicates already collapsed.
pub type Object<'a> = Vec<(Text<'a>, Value<'a>)>;

/// A parsed JSON value.
///
/// Text is borrowed from the source unless an escape forced a copy, so the tree
/// owns nothing it does not have to and stays cheap to keep alive beside the
/// input buffer.
#[derive(Clone, Debug, PartialEq)]
pub enum Value<'a> {
    Null,
    Bool(bool),
    Number(Number<'a>),
    String(Text<'a>),
    Array(Vec<Value<'a>>),
    Object(Object<'a>),
}

impl<'a> Value<'a> {
    /// The JSON kind name of this value.
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool(_) => "bool",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        }
    }

    /// This value as a number, if it is one.
    pub fn as_number(&self) -> Option<&Number<'a>> {
        match self {
            Value::Number(number) => Some(number),
            _ => None,
        }
    }

    /// This value as text, if it is a string.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text.as_ref()),
            _ => None,
        }
    }

    /// This value as array items, if it is an array.
    pub fn as_array(&self) -> Option<&[Value<'a>]> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    /// This value as object entries, if it is an object.
    pub fn as_object(&self) -> Option<&Object<'a>> {
        match self {
            Value::Object(entries) => Some(entries),
            _ => None,
        }
    }

    /// Look up a decoded key in this value when it is an object.
    pub fn get(&self, key: &str) -> Option<&Value<'a>> {
        match self {
            Value::Object(entries) => object_get(entries, key),
            _ => None,
        }
    }
}

/// Look up a decoded key, comparing decoded text so escape spelling cannot
/// create distinct keys.
pub fn object_get<'v, 'a>(entries: &'v Object<'a>, key: &str) -> Option<&'v Value<'a>> {
    entries
        .iter()
        .find(|(entry_key, _)| entry_key.as_ref() == key)
        .map(|(_, value)| value)
}

/// How a value ended, which decides whether the next value may abut it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueEnd {
    /// The value was an object or array, so its end is unambiguous.
    Container,
    /// The value was a number, string, `true`, `false` or `null`.
    Scalar,
}

/// Whether a value that starts with `next` may follow, with no whitespace, a
/// value that ended this way.
///
/// This is the whole sequence admission rule:
///
/// - a container self-delimits, so any value may follow it: `{}{}`, `[1][2]`,
///   `[1]true`, `[1]"x"`, `[1]1` and `[1]-2` are all admitted;
/// - a scalar token cannot run into `{` or `[`, so an opening container after a
///   scalar is admitted as well: `1[2]` and `true[2]` read the scalar first;
/// - any other neighbour is a boundary violation, because the next byte could
///   have continued the scalar token: `1true`, `truefalse`, `1-2`, `null1` and
///   `"a""b"` are rejected, and `01` is rejected by the number grammar itself.
///
/// Any amount of JSON whitespace is always a valid separator.
pub fn admits_adjacent_value(end: ValueEnd, next: u8) -> bool {
    match end {
        ValueEnd::Container => true,
        ValueEnd::Scalar => matches!(next, b'{' | b'['),
    }
}

/// Whether `byte` ends a value in some admitted context, so a token that stops
/// in front of it is complete.
///
/// JSON whitespace, the end of the input, a sibling separator, an object or array
/// terminator and an opening container all end a value; [`admits_adjacent_value`]
/// is why an opening container counts too.
fn ends_value(byte: u8) -> bool {
    JSON_WHITESPACE.contains(&byte) || matches!(byte, b',' | b']' | b'}' | b'{' | b'[')
}

/// One value parsed from a checked prefix, with the offsets that bound it.
#[derive(Clone, Debug)]
pub struct Prefix<'a> {
    /// The parsed value.
    pub value: Value<'a>,
    /// Offset of the value's first byte, after any leading whitespace.
    pub start: usize,
    /// Offset one past the value's last byte.
    pub end: usize,
    /// Nodes consumed while parsing this value.
    pub nodes: usize,
    /// How the value ended, for the adjacency rule.
    pub end_kind: ValueEnd,
}

impl Prefix<'_> {
    /// Whether this value's end is unambiguous with no separator: a container
    /// self-delimits, while a scalar is only ever followed by an opening
    /// container, never by another scalar.
    pub fn self_delimiting(&self) -> bool {
        matches!(self.end_kind, ValueEnd::Container)
    }
}

/// A lexed number that the admitted model deliberately excludes.
///
/// The three families stay distinct on purpose: each one is a well-formed JSON
/// number the integer-only model cannot hold, so none of them may be reported as
/// malformed JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsupported {
    /// `-0`: negative zero is not an admitted integer literal.
    NegativeZero,
    /// An integer whose magnitude does not fit `u64` or `i64`.
    IntegerOutOfRange,
    /// A fraction or exponent, which the integer-only model never holds.
    FractionOrExponent,
}

impl Unsupported {
    /// Stable, machine-readable identifier.
    pub fn code(self) -> &'static str {
        match self {
            Unsupported::NegativeZero => "unsupported.negative_zero",
            Unsupported::IntegerOutOfRange => "unsupported.integer_out_of_range",
            Unsupported::FractionOrExponent => "unsupported.fraction_or_exponent",
        }
    }

    /// Human-readable explanation.
    pub fn message(self) -> &'static str {
        match self {
            Unsupported::NegativeZero => "negative zero is outside the admitted model",
            Unsupported::IntegerOutOfRange => "integer magnitude exceeds the exact integer range",
            Unsupported::FractionOrExponent => {
                "fraction or exponent is outside the admitted integer model"
            }
        }
    }
}

/// Why a parse failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The input bytes were not valid UTF-8.
    InvalidUtf8,
    /// The input exceeded [`Limits::max_input`].
    InputTooLarge,
    /// The tree exceeded [`Limits::max_nodes`].
    TooManyNodes,
    /// Containers nested deeper than [`Limits::max_nesting`].
    NestingTooDeep,
    /// The input ended inside a value.
    UnexpectedEof,
    /// A byte appeared where the grammar does not allow it.
    UnexpectedByte(u8),
    /// A complete value was followed by whitespace and more content.
    TrailingBytes,
    /// A scalar was followed immediately by another value.
    ScalarBoundary,
    /// A string literal never closed.
    UnterminatedString,
    /// A raw byte below `0x20` appeared inside a string.
    RawControlInString(u8),
    /// A backslash introduced a byte that is not a JSON escape.
    InvalidEscape(u8),
    /// A `\u` escape did not name four hex digits.
    InvalidUnicodeEscape,
    /// A `\u` escape held an unpaired UTF-16 surrogate.
    LoneSurrogate(u16),
    /// A number outside the admitted model; reported only after full lexing.
    Unsupported(Unsupported),
    /// A parse step consumed no input, which would break prefix progress.
    NoProgress,
}

impl ErrorKind {
    /// Stable, machine-readable identifier for this failure.
    pub fn code(&self) -> &'static str {
        match self {
            ErrorKind::InvalidUtf8 => "invalid_utf8",
            ErrorKind::InputTooLarge => "limit.input",
            ErrorKind::TooManyNodes => "limit.nodes",
            ErrorKind::NestingTooDeep => "limit.nesting",
            ErrorKind::UnexpectedEof => "syntax.eof",
            ErrorKind::UnexpectedByte(_) => "syntax.byte",
            ErrorKind::TrailingBytes => "syntax.trailing",
            ErrorKind::ScalarBoundary => "syntax.scalar_boundary",
            ErrorKind::UnterminatedString => "syntax.unterminated_string",
            ErrorKind::RawControlInString(_) => "syntax.raw_control",
            ErrorKind::InvalidEscape(_) => "syntax.invalid_escape",
            ErrorKind::InvalidUnicodeEscape => "syntax.invalid_unicode_escape",
            ErrorKind::LoneSurrogate(_) => "syntax.lone_surrogate",
            ErrorKind::Unsupported(unsupported) => unsupported.code(),
            ErrorKind::NoProgress => "internal.no_progress",
        }
    }

    /// Human-readable explanation.
    pub fn message(&self) -> String {
        match self {
            ErrorKind::InvalidUtf8 => "input is not valid UTF-8".to_string(),
            ErrorKind::InputTooLarge => format!("input exceeds the {MAX_INPUT_BYTES} byte ceiling"),
            ErrorKind::TooManyNodes => format!("tree exceeds the {MAX_NODES} node ceiling"),
            ErrorKind::NestingTooDeep => {
                format!("containers nest deeper than {MAX_NESTING} levels")
            }
            ErrorKind::UnexpectedEof => "input ended inside a value".to_string(),
            ErrorKind::UnexpectedByte(byte) => format!("unexpected byte 0x{byte:02x}"),
            ErrorKind::TrailingBytes => "content after the value".to_string(),
            ErrorKind::ScalarBoundary => {
                "a scalar must be followed by whitespace or end of input".to_string()
            }
            ErrorKind::UnterminatedString => "string literal never closed".to_string(),
            ErrorKind::RawControlInString(byte) => {
                format!("raw control byte 0x{byte:02x} inside a string")
            }
            ErrorKind::InvalidEscape(byte) => format!("invalid escape 0x{byte:02x}"),
            ErrorKind::InvalidUnicodeEscape => "unicode escape needs four hex digits".to_string(),
            ErrorKind::LoneSurrogate(unit) => format!("unpaired UTF-16 surrogate 0x{unit:04x}"),
            ErrorKind::Unsupported(unsupported) => unsupported.message().to_string(),
            ErrorKind::NoProgress => "parser made no progress".to_string(),
        }
    }
}

impl From<StringError> for Error {
    fn from(error: StringError) -> Self {
        let kind = match error.kind {
            StringErrorKind::Unterminated => ErrorKind::UnterminatedString,
            StringErrorKind::RawControl(byte) => ErrorKind::RawControlInString(byte),
            StringErrorKind::InvalidEscape(byte) => ErrorKind::InvalidEscape(byte),
            StringErrorKind::InvalidUnicodeEscape => ErrorKind::InvalidUnicodeEscape,
            StringErrorKind::LoneSurrogate(unit) => ErrorKind::LoneSurrogate(unit),
            StringErrorKind::InvalidUtf8 => ErrorKind::InvalidUtf8,
        };
        Error {
            kind,
            offset: error.offset,
        }
    }
}

/// A parse failure with the byte offset that produced it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub offset: usize,
}

impl Error {
    fn new(kind: ErrorKind, offset: usize) -> Self {
        Self { kind, offset }
    }

    /// Stable, machine-readable identifier for this failure.
    pub fn code(&self) -> &'static str {
        self.kind.code()
    }

    /// Human-readable explanation.
    pub fn message(&self) -> String {
        self.kind.message()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "json error at byte {}: {} [{}]",
            self.offset,
            self.kind.message(),
            self.kind.code()
        )
    }
}

/// Parse exactly one value plus optional surrounding whitespace.
pub fn parse(input: &[u8]) -> Result<Value<'_>, Error> {
    parse_with(input, Limits::DEFAULT)
}

/// Parse exactly one value plus optional surrounding whitespace, with limits.
pub fn parse_with(input: &[u8], limits: Limits) -> Result<Value<'_>, Error> {
    let mut parser = Parser::at(input, 0, limits)?;
    parser.skip_whitespace();
    let (value, end_kind) = parser.value()?;
    let value_end = parser.pos;
    parser.skip_whitespace();
    if let Some(next) = parser.peek() {
        let adjacent = parser.pos == value_end;
        // A second value is trailing content, unless the neighbour could have
        // continued a scalar token, which is the sharper boundary diagnostic.
        let kind = if adjacent && !admits_adjacent_value(end_kind, next) {
            ErrorKind::ScalarBoundary
        } else {
            ErrorKind::TrailingBytes
        };
        return Err(Error::new(kind, parser.pos));
    }
    Ok(value)
}

/// Parse one value that starts at or after `start`, leaving the rest untouched.
///
/// This is the checked prefix form: the returned [`Prefix`] carries the exact
/// byte range of the value and proves that parsing advanced, so a caller can
/// walk a stream without ever looping in place.
pub fn parse_prefix(input: &[u8], start: usize) -> Result<Prefix<'_>, Error> {
    parse_prefix_with(input, start, Limits::DEFAULT)
}

/// Parse one value at or after `start`, with limits.
pub fn parse_prefix_with(input: &[u8], start: usize, limits: Limits) -> Result<Prefix<'_>, Error> {
    let mut parser = Parser::at(input, start, limits)?;
    parser.skip_whitespace();
    let value_start = parser.pos;
    let (value, end_kind) = parser.value()?;
    Ok(Prefix {
        value,
        start: value_start,
        end: parser.pos,
        nodes: parser.nodes,
        end_kind,
    })
}

/// Parse a whitespace-separated sequence of values, admitting adjacency only
/// after self-delimiting containers.
///
/// [`admits_adjacent_value`] is the rule; [`JSON_WHITESPACE`] is the only
/// separator that may appear between values.
pub fn parse_sequence(input: &[u8]) -> Result<Vec<Value<'_>>, Error> {
    parse_sequence_with(input, Limits::DEFAULT)
}

/// Parse a value sequence with limits, sharing one node budget across it.
pub fn parse_sequence_with(input: &[u8], limits: Limits) -> Result<Vec<Value<'_>>, Error> {
    let mut parser = Parser::at(input, 0, limits)?;
    let mut values = Vec::new();
    parser.skip_whitespace();
    while parser.peek().is_some() {
        let (value, end_kind) = parser.value()?;
        values.push(value);
        let value_end = parser.pos;
        parser.skip_whitespace();
        let next = match parser.peek() {
            Some(next) => next,
            None => break,
        };
        if parser.pos == value_end && !admits_adjacent_value(end_kind, next) {
            return Err(Error::new(ErrorKind::ScalarBoundary, parser.pos));
        }
    }
    Ok(values)
}

/// Decoded-key index for one object, so duplicate lookup stays O(1) per key
/// instead of rescanning every entry.
///
/// The index stores a 64-bit hash of the decoded key and one entry offset. A
/// hash mismatch of that candidate is a collision, and the true entry is then
/// found by comparison, so correctness never depends on the hash.
#[derive(Default)]
struct KeyIndex {
    slots: HashMap<u64, usize>,
}

impl KeyIndex {
    fn find(&self, entries: &Object<'_>, key: &str) -> Option<usize> {
        let candidate = *self.slots.get(&hash_key(key))?;
        if entries.get(candidate).map(|entry| entry.0.as_ref()) == Some(key) {
            return Some(candidate);
        }
        entries
            .iter()
            .position(|entry| entry.0.as_ref() == key)
    }

    fn record(&mut self, key: &str, entry: usize) {
        self.slots.entry(hash_key(key)).or_insert(entry);
    }
}

fn hash_key(key: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

/// A single-pass parser over one validated byte slice.
struct Parser<'a> {
    input: &'a [u8],
    pos: usize,
    nodes: usize,
    depth: usize,
    limits: Limits,
}

impl<'a> Parser<'a> {
    fn at(input: &'a [u8], start: usize, limits: Limits) -> Result<Self, Error> {
        if input.len() > limits.max_input {
            return Err(Error::new(ErrorKind::InputTooLarge, 0));
        }
        if let Err(error) = std::str::from_utf8(input) {
            return Err(Error::new(ErrorKind::InvalidUtf8, error.valid_up_to()));
        }
        if start > input.len() {
            return Err(Error::new(ErrorKind::UnexpectedEof, start));
        }
        Ok(Self {
            input,
            pos: start,
            nodes: 0,
            depth: 0,
            limits,
        })
    }

    fn peek(&self) -> Option<u8> {
        self.input.get(self.pos).copied()
    }

    /// Advance the cursor by `count`, refusing to wrap or to pass the end.
    fn advance(&mut self, count: usize) -> Result<(), Error> {
        let next = match self.pos.checked_add(count) {
            Some(next) if next <= self.input.len() => next,
            _ => return Err(Error::new(ErrorKind::UnexpectedEof, self.pos)),
        };
        self.pos = next;
        Ok(())
    }

    fn bump(&mut self) -> Result<u8, Error> {
        let byte = match self.peek() {
            Some(byte) => byte,
            None => return Err(Error::new(ErrorKind::UnexpectedEof, self.pos)),
        };
        self.advance(1)?;
        Ok(byte)
    }

    fn skip_whitespace(&mut self) {
        while let Some(byte) = self.peek() {
            if JSON_WHITESPACE.contains(&byte) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect(&mut self, wanted: u8) -> Result<(), Error> {
        match self.peek() {
            Some(byte) if byte == wanted => self.advance(1),
            Some(byte) => Err(Error::new(ErrorKind::UnexpectedByte(byte), self.pos)),
            None => Err(Error::new(ErrorKind::UnexpectedEof, self.pos)),
        }
    }

    /// Count one node, duplicate object values included, before growing.
    fn node(&mut self) -> Result<(), Error> {
        match self.nodes.checked_add(1) {
            Some(count) if count <= self.limits.max_nodes => {
                self.nodes = count;
                Ok(())
            }
            _ => Err(Error::new(ErrorKind::TooManyNodes, self.pos)),
        }
    }

    /// Charge one nesting level, or refuse before the value is parsed.
    fn enter(&mut self) -> Result<(), Error> {
        match self.depth.checked_add(1) {
            Some(depth) if depth <= self.limits.max_nesting => {
                self.depth = depth;
                Ok(())
            }
            _ => Err(Error::new(ErrorKind::NestingTooDeep, self.pos)),
        }
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    /// Parse one value and report how it ended.
    ///
    /// Every value consumes one level before it is parsed, so the root sits at
    /// level 1 and a child of a container at level `n` sits at level `n + 1`. A
    /// scalar at level 64 is therefore admitted, an empty container at level 64
    /// is admitted too because it places no child, and any value at level 65 is
    /// refused.
    fn value(&mut self) -> Result<(Value<'a>, ValueEnd), Error> {
        self.node()?;
        self.enter()?;
        let parsed = self.value_body();
        self.leave();
        parsed
    }

    /// Parse one value's own bytes, at the level [`Parser::value`] charged.
    fn value_body(&mut self) -> Result<(Value<'a>, ValueEnd), Error> {
        let start = self.pos;
        let byte = match self.peek() {
            Some(byte) => byte,
            None => return Err(Error::new(ErrorKind::UnexpectedEof, self.pos)),
        };
        let (value, end_kind) = match byte {
            b'{' => (self.object()?, ValueEnd::Container),
            b'[' => (self.array()?, ValueEnd::Container),
            b'"' => {
                self.advance(1)?;
                (Value::String(self.string()?), ValueEnd::Scalar)
            }
            b't' => {
                self.keyword(b"true")?;
                (Value::Bool(true), ValueEnd::Scalar)
            }
            b'f' => {
                self.keyword(b"false")?;
                (Value::Bool(false), ValueEnd::Scalar)
            }
            b'n' => {
                self.keyword(b"null")?;
                (Value::Null, ValueEnd::Scalar)
            }
            b'-' | b'0'..=b'9' => (self.number()?, ValueEnd::Scalar),
            other => return Err(Error::new(ErrorKind::UnexpectedByte(other), self.pos)),
        };
        // Checked positive prefix progress: a value must consume input, or a
        // prefix walk could spin in place.
        if self.pos <= start {
            return Err(Error::new(ErrorKind::NoProgress, start));
        }
        Ok((value, end_kind))
    }

    fn keyword(&mut self, word: &[u8]) -> Result<(), Error> {
        for &wanted in word {
            let offset = self.pos;
            let byte = self.bump()?;
            if byte != wanted {
                return Err(Error::new(ErrorKind::UnexpectedByte(byte), offset));
            }
        }
        Ok(())
    }

    fn string(&mut self) -> Result<Text<'a>, Error> {
        let input = self.input;
        let (text, end) = decode_string(input, self.pos)?;
        self.pos = end;
        Ok(text)
    }

    /// Lex one complete number token, then decide whether it is in scope.
    ///
    /// The token is only complete once the byte after it ends a value, so a
    /// continuation such as the second dot of `9.5.2` is malformed syntax before
    /// any unsupported report is reached. An admitted neighbour, a separator, a
    /// terminator or the end of the input leaves the token whole, and only then
    /// does its value decide between the three unsupported families.
    fn number(&mut self) -> Result<Value<'a>, Error> {
        let start = self.pos;
        let negative = self.peek() == Some(b'-');
        if negative {
            self.advance(1)?;
        }
        match self.peek() {
            Some(b'0') => {
                self.advance(1)?;
                // Strict JSON: a leading zero cannot be followed by a digit.
                if let Some(byte @ b'0'..=b'9') = self.peek() {
                    return Err(Error::new(ErrorKind::UnexpectedByte(byte), self.pos));
                }
            }
            Some(b'1'..=b'9') => {
                self.advance(1)?;
                self.digits();
            }
            Some(byte) => return Err(Error::new(ErrorKind::UnexpectedByte(byte), self.pos)),
            None => return Err(Error::new(ErrorKind::UnexpectedEof, self.pos)),
        }
        let mut fractional = false;
        if self.peek() == Some(b'.') {
            fractional = true;
            self.advance(1)?;
            self.require_digits()?;
        }
        let mut exponent = false;
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            exponent = true;
            self.advance(1)?;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.advance(1)?;
            }
            self.require_digits()?;
        }

        // Malformed syntax outranks an unsupported value: the token only ends
        // here if the next byte could not have continued it.
        if let Some(next) = self.peek() {
            if !ends_value(next) {
                return Err(Error::new(ErrorKind::ScalarBoundary, self.pos));
            }
        }

        let input = self.input;
        let literal = match input.get(start..self.pos) {
            Some(bytes) => bytes,
            None => return Err(Error::new(ErrorKind::UnexpectedEof, start)),
        };
        let text = match std::str::from_utf8(literal) {
            Ok(text) => text,
            Err(error) => {
                return Err(Error::new(
                    ErrorKind::InvalidUtf8,
                    start + error.valid_up_to(),
                ));
            }
        };
        let num = if fractional || exponent {
            // The token is complete and well formed, and still out of scope: the
            // admitted model holds integers only.
            return Err(Error::new(
                ErrorKind::Unsupported(Unsupported::FractionOrExponent),
                start,
            ));
        } else if negative {
            if text == "-0" {
                return Err(Error::new(
                    ErrorKind::Unsupported(Unsupported::NegativeZero),
                    start,
                ));
            }
            match text.parse::<i64>() {
                Ok(value) => Num::I64(value),
                Err(_) => {
                    return Err(Error::new(
                        ErrorKind::Unsupported(Unsupported::IntegerOutOfRange),
                        start,
                    ));
                }
            }
        } else {
            match text.parse::<u64>() {
                Ok(value) => Num::U64(value),
                Err(_) => {
                    return Err(Error::new(
                        ErrorKind::Unsupported(Unsupported::IntegerOutOfRange),
                        start,
                    ));
                }
            }
        };
        Ok(Value::Number(Number {
            num,
            literal: Cow::Borrowed(text),
        }))
    }

    fn digits(&mut self) {
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
    }

    fn require_digits(&mut self) -> Result<(), Error> {
        match self.peek() {
            Some(b'0'..=b'9') => {
                self.digits();
                Ok(())
            }
            Some(byte) => Err(Error::new(ErrorKind::UnexpectedByte(byte), self.pos)),
            None => Err(Error::new(ErrorKind::UnexpectedEof, self.pos)),
        }
    }

    fn array(&mut self) -> Result<Value<'a>, Error> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.advance(1)?;
            return Ok(Value::Array(items));
        }
        loop {
            let (item, _) = self.value()?;
            items.push(item);
            self.skip_whitespace();
            let offset = self.pos;
            match self.bump()? {
                b',' => {
                    self.skip_whitespace();
                }
                b']' => break,
                other => return Err(Error::new(ErrorKind::UnexpectedByte(other), offset)),
            }
        }
        Ok(Value::Array(items))
    }

    fn object(&mut self) -> Result<Value<'a>, Error> {
        self.expect(b'{')?;
        let mut entries: Object<'a> = Vec::new();
        let mut index = KeyIndex::default();
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.advance(1)?;
            return Ok(Value::Object(entries));
        }
        loop {
            // `expect` already consumed the opening quote.
            self.expect(b'"')?;
            let key = self.string()?;
            self.skip_whitespace();
            self.expect(b':')?;
            self.skip_whitespace();
            let (value, _) = self.value()?;
            // Decoded equal keys keep the first position and take the last
            // value, matching the original tool's observed behaviour.
            match index.find(&entries, &key) {
                Some(existing) => entries[existing].1 = value,
                None => {
                    index.record(&key, entries.len());
                    entries.push((key, value));
                }
            }
            self.skip_whitespace();
            let offset = self.pos;
            match self.bump()? {
                b',' => {
                    self.skip_whitespace();
                }
                b'}' => break,
                other => return Err(Error::new(ErrorKind::UnexpectedByte(other), offset)),
            }
        }
        Ok(Value::Object(entries))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code_of(input: &str) -> &'static str {
        parse(input.as_bytes()).unwrap_err().code()
    }

    fn sequence_code_of(input: &str) -> &'static str {
        parse_sequence(input.as_bytes()).unwrap_err().code()
    }

    #[test]
    fn ceilings_are_pinned() {
        assert_eq!(MAX_INPUT_BYTES, 16 * 1024 * 1024);
        assert_eq!(MAX_NODES, 250_000);
        assert_eq!(MAX_NESTING, 64);
        assert_eq!(JSON_WHITESPACE, [b' ', b'\t', b'\n', b'\r']);
        assert_eq!(Limits::default(), Limits::DEFAULT);
        assert_eq!(Limits::DEFAULT.max_input, MAX_INPUT_BYTES);
        assert_eq!(Limits::DEFAULT.max_nodes, MAX_NODES);
        assert_eq!(Limits::DEFAULT.max_nesting, MAX_NESTING);
    }

    #[test]
    fn parses_scalars_and_containers() {
        assert_eq!(parse(b"null").unwrap(), Value::Null);
        assert_eq!(parse(b" true ").unwrap(), Value::Bool(true));
        assert_eq!(parse(b"false").unwrap(), Value::Bool(false));
        assert_eq!(parse(b"\"hi\"").unwrap().as_text(), Some("hi"));
        assert_eq!(parse(b"[]").unwrap(), Value::Array(Vec::new()));
        assert_eq!(parse(b"{}").unwrap(), Value::Object(Vec::new()));
        let array = parse(b"[1,\"two\",[],{\"a\":null}]").unwrap();
        assert_eq!(array.as_array().unwrap().len(), 4);
        assert_eq!(array.kind(), "array");
        let object = parse(b"{\"a\":{\"b\":true}}").unwrap();
        assert_eq!(object.get("a").unwrap().get("b"), Some(&Value::Bool(true)));
        assert_eq!(object.get("missing"), None);
        assert_eq!(object.get("a").unwrap().kind(), "object");
    }

    #[test]
    fn every_json_whitespace_byte_is_insignificant() {
        let input = b" \t\r\n[ \t1\r,\n2 ] \t\r\n";
        assert_eq!(parse(input).unwrap().as_array().unwrap().len(), 2);
        // A vertical tab is not JSON whitespace.
        assert_eq!(code_of("[\u{000b}1]"), "syntax.byte");
    }

    #[test]
    fn integers_keep_exact_values_and_literals() {
        let value = parse(b"18446744073709551615").unwrap();
        let number = value.as_number().unwrap();
        assert_eq!(number.num, Num::U64(u64::MAX));
        assert_eq!(number.as_u64(), Some(u64::MAX));
        assert_eq!(number.as_i64(), None);
        assert_eq!(number.literal(), "18446744073709551615");

        let value = parse(b"0").unwrap();
        assert_eq!(value.as_number().unwrap().num, Num::U64(0));

        // The u64 side reaches one past i64::MAX, exactly.
        let value = parse(b"9223372036854775808").unwrap();
        assert_eq!(value.as_number().unwrap().num, Num::U64(1 << 63));

        let value = parse(b"-9223372036854775808").unwrap();
        let number = value.as_number().unwrap();
        assert_eq!(number.num, Num::I64(i64::MIN));
        assert_eq!(number.as_i64(), Some(i64::MIN));
        assert_eq!(number.as_u64(), None);
        assert_eq!(number.literal(), "-9223372036854775808");

        let value = parse(b"-7").unwrap();
        assert_eq!(value.as_number().unwrap().num, Num::I64(-7));

        // Rendering emits the exact literal, so the extreme integers round-trip.
        let source = "[18446744073709551615,-9223372036854775808,0]";
        let value = parse(source.as_bytes()).unwrap();
        let rendered =
            crate::render::render(&value, crate::render::Options::COMPACT).expect("render fits");
        assert_eq!(rendered.as_bytes(), source.as_bytes());
    }

    #[test]
    fn fractions_and_exponents_are_out_of_scope() {
        // Every well-formed fraction or exponent is refused, including finite
        // values and values that are mathematically integers.
        for input in [
            "1.0", "1e0", "1E0", "0.0", "1.500", "1E+2", "1e-2", "-1.5", "-0.0", "-0e0",
            "1e999",
        ] {
            let error = parse(input.as_bytes()).unwrap_err();
            assert_eq!(
                error.kind,
                ErrorKind::Unsupported(Unsupported::FractionOrExponent),
                "{input:?}"
            );
            assert_eq!(error.code(), "unsupported.fraction_or_exponent", "{input:?}");
            assert_eq!(error.offset, 0);
            assert!(!error.code().starts_with("syntax."), "{input:?}");
        }

        // The token is lexed first, so malformed syntax keeps its own code.
        assert_eq!(code_of("1."), "syntax.eof");
        assert_eq!(code_of("1e"), "syntax.eof");
        assert_eq!(code_of("1e+"), "syntax.eof");
        assert_eq!(code_of("1.e5"), "syntax.byte");
        assert_eq!(code_of("1.5e"), "syntax.eof");
        assert_eq!(code_of(".5"), "syntax.byte");
    }

    #[test]
    fn strings_borrow_unless_an_escape_forces_a_copy() {
        let value = parse(b"\"plain\"").unwrap();
        assert!(matches!(value, Value::String(Cow::Borrowed("plain"))));

        let value = parse(b"\"a\\nb\"").unwrap();
        assert!(matches!(value, Value::String(Cow::Owned(_))));
        assert_eq!(value.as_text(), Some("a\nb"));

        let value = parse(b"\"\\ud83d\\ude00\"").unwrap();
        assert_eq!(value.as_text(), Some("\u{1f600}"));
    }

    #[test]
    fn duplicate_keys_keep_first_position_and_last_value() {
        let value = parse(br#"{"a":1,"b":2,"a":3}"#).unwrap();
        let entries = value.as_object().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, "a");
        assert_eq!(entries[0].1.as_number().unwrap().as_u64(), Some(3));
        assert_eq!(entries[1].0, "b");
        assert_eq!(entries[1].1.as_number().unwrap().as_u64(), Some(2));
    }

    #[test]
    fn duplicate_lookup_compares_decoded_keys() {
        let value = parse(br#"{"\u0061":1,"a":2,"\ud83d\ude00":3,"\u00e9":4}"#).unwrap();
        let entries = value.as_object().unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].0, "a");
        assert_eq!(entries[0].1.as_number().unwrap().as_u64(), Some(2));
        assert_eq!(entries[1].0, "\u{1f600}");
        assert_eq!(entries[2].0, "\u{00e9}");
        assert_eq!(
            value.get("a").unwrap().as_number().unwrap().as_u64(),
            Some(2)
        );

        let mut many = String::from("{");
        for index in 0..64 {
            if index > 0 {
                many.push(',');
            }
            many.push_str(&format!("\"k{index}\":{index}"));
        }
        many.push_str(",\"k63\":999}");
        let value = parse(many.as_bytes()).unwrap();
        let entries = value.as_object().unwrap();
        assert_eq!(entries.len(), 64);
        assert_eq!(entries[63].0, "k63");
        assert_eq!(entries[63].1.as_number().unwrap().as_u64(), Some(999));
    }

    #[test]
    fn unicode_keys_are_not_normalized() {
        let value = parse("{\"\u{00e9}\":1,\"e\u{0301}\":2}".as_bytes()).unwrap();
        assert_eq!(value.as_object().unwrap().len(), 2);
        assert_eq!(
            value.get("\u{00e9}").unwrap().as_number().unwrap().as_u64(),
            Some(1)
        );
        assert_eq!(
            value
                .get("e\u{0301}")
                .unwrap()
                .as_number()
                .unwrap()
                .as_u64(),
            Some(2)
        );
    }

    #[test]
    fn rejects_malformed_grammar() {
        for input in [
            "",
            "[",
            "]",
            "[1,]",
            "{\"a\":1,}",
            "{\"a\"}",
            "{a:1}",
            "{\"a\":}",
            "{},",
            "01",
            "-01",
            "-",
            "1.",
            "1.e5",
            "1e",
            "1e+",
            ".5",
            "+1",
            "NaN",
            "tru",
            "truu",
            "'a'",
            "[1 2]",
            "{1:2}",
        ] {
            let error = parse(input.as_bytes()).unwrap_err();
            assert!(
                error.code().starts_with("syntax."),
                "{input:?} produced {}",
                error.code()
            );
        }
    }

    #[test]
    fn rejects_scalar_boundary_violations() {
        assert_eq!(code_of("1-2"), "syntax.scalar_boundary");
        assert_eq!(code_of("truefalse"), "syntax.scalar_boundary");
        assert_eq!(code_of("1true"), "syntax.scalar_boundary");
        assert_eq!(code_of("null1"), "syntax.scalar_boundary");
        assert_eq!(code_of("\"a\"\"b\""), "syntax.scalar_boundary");
    }

    #[test]
    fn rejects_trailing_content_after_a_complete_value() {
        assert_eq!(code_of("1 2"), "syntax.trailing");
        assert_eq!(code_of("{}[]"), "syntax.trailing");
        assert_eq!(code_of("{} x"), "syntax.trailing");
        assert_eq!(code_of("[1]{}"), "syntax.trailing");
        // An admitted adjacency is a second value, so `parse` calls it trailing
        // content rather than a scalar boundary.
        assert_eq!(code_of("1[2]"), "syntax.trailing");
        assert_eq!(code_of("true[2]"), "syntax.trailing");
        assert_eq!(code_of("1{}"), "syntax.trailing");
    }

    #[test]
    fn rejects_invalid_string_bytes() {
        assert_eq!(code_of("\"a\tb\""), "syntax.raw_control");
        assert_eq!(code_of("\"abc"), "syntax.unterminated_string");
        assert_eq!(code_of("\"a\\qb\""), "syntax.invalid_escape");
        assert_eq!(code_of("\"\\u12\""), "syntax.invalid_unicode_escape");
        assert_eq!(code_of("\"\\ud83d\""), "syntax.lone_surrogate");
        let error = parse(b"\"a\x01b\"").unwrap_err();
        assert_eq!(error.kind, ErrorKind::RawControlInString(0x01));
        assert_eq!(error.offset, 2);
    }

    #[test]
    fn rejects_invalid_utf8_with_its_offset() {
        let error = parse(b"{\"a\":\"\xff\"}").unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidUtf8);
        assert_eq!(error.offset, 6);
        assert_eq!(parse(b"\"\xc3\"").unwrap_err().code(), "invalid_utf8");
    }

    #[test]
    fn unsupported_integers_are_reported_after_full_lexing() {
        assert_eq!(code_of("-0"), "unsupported.negative_zero");
        assert_eq!(code_of("-0 "), "unsupported.negative_zero");
        assert_eq!(code_of("-0]"), "unsupported.negative_zero");
        assert_eq!(
            code_of("18446744073709551616"),
            "unsupported.integer_out_of_range"
        );
        assert_eq!(
            code_of("-9223372036854775809"),
            "unsupported.integer_out_of_range"
        );
        assert_eq!(
            code_of("99999999999999999999999"),
            "unsupported.integer_out_of_range"
        );
        // The exact ceilings of both integer ranges are inside the model.
        assert!(parse(b"18446744073709551615").is_ok());
        assert!(parse(b"-9223372036854775808").is_ok());
        assert_eq!(
            parse(b"18446744073709551616").unwrap_err().kind,
            ErrorKind::Unsupported(Unsupported::IntegerOutOfRange)
        );
        assert_eq!(
            parse(b"-9223372036854775809").unwrap_err().kind,
            ErrorKind::Unsupported(Unsupported::IntegerOutOfRange)
        );

        // The three unsupported families never look like malformed JSON.
        for input in ["-0", "18446744073709551616", "1.0"] {
            let code = code_of(input);
            assert!(code.starts_with("unsupported."), "{input:?} gave {code}");
        }

        let error = parse(b"-0").unwrap_err();
        assert_eq!(
            error.kind,
            ErrorKind::Unsupported(Unsupported::NegativeZero)
        );
        assert_eq!(error.offset, 0);
        assert!(error.to_string().contains("unsupported.negative_zero"));
    }

    #[test]
    fn limits_are_enforced_before_growth() {
        let tiny_input = Limits {
            max_input: 2,
            ..Limits::DEFAULT
        };
        assert_eq!(
            parse_with(b"[1]", tiny_input).unwrap_err().code(),
            "limit.input"
        );
        assert_eq!(
            parse_with(b"[]", tiny_input).unwrap(),
            Value::Array(Vec::new())
        );

        let tiny_nodes = Limits {
            max_nodes: 3,
            ..Limits::DEFAULT
        };
        assert_eq!(
            parse_with(b"[1,2]", tiny_nodes)
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            parse_with(b"[1,2,3]", tiny_nodes).unwrap_err().code(),
            "limit.nodes"
        );
        // Duplicate object values count against the same budget: the root object
        // plus both values is three nodes.
        let duplicate_limit = Limits {
            max_nodes: 2,
            ..Limits::DEFAULT
        };
        assert_eq!(
            parse_with(br#"{"a":1,"a":2}"#, duplicate_limit)
                .unwrap_err()
                .code(),
            "limit.nodes"
        );

        // Every value consumes one level, the root included, so two levels
        // admit the root and one child of it.
        let deep = Limits {
            max_nesting: 2,
            ..Limits::DEFAULT
        };
        assert!(parse_with(b"[1]", deep).is_ok());
        assert!(parse_with(b"[[]]", deep).is_ok());
        assert_eq!(
            parse_with(b"[[1]]", deep).unwrap_err().code(),
            "limit.nesting"
        );
        assert_eq!(
            parse_with(b"[[[]]]", deep).unwrap_err().code(),
            "limit.nesting"
        );
    }

    #[test]
    fn depth_counts_the_root_and_every_child_value() {
        let arrays = |levels: usize| format!("{}{}", "[".repeat(levels), "]".repeat(levels));
        let arrays_around_scalar =
            |levels: usize| format!("{}1{}", "[".repeat(levels), "]".repeat(levels));
        // `levels` nested objects whose innermost one is empty.
        let objects = |levels: usize| {
            format!(
                "{}{}{}",
                "{\"a\":".repeat(levels - 1),
                "{}",
                "}".repeat(levels - 1)
            )
        };
        let objects_around_scalar =
            |levels: usize| format!("{}1{}", "{\"a\":".repeat(levels), "}".repeat(levels));
        let arrays_around_object =
            |levels: usize| format!("{}{{}}{}", "[".repeat(levels), "]".repeat(levels));

        // An empty container at level 64 is admitted: it places no child.
        assert!(parse(arrays(MAX_NESTING).as_bytes()).is_ok());
        assert!(parse(objects(MAX_NESTING).as_bytes()).is_ok());
        assert_eq!(
            parse(arrays(MAX_NESTING + 1).as_bytes())
                .unwrap_err()
                .code(),
            "limit.nesting"
        );
        assert_eq!(
            parse(objects(MAX_NESTING + 1).as_bytes())
                .unwrap_err()
                .code(),
            "limit.nesting"
        );

        // A scalar at level 64 is admitted and its counterpart at level 65 is
        // not, for arrays and objects alike.
        assert!(parse(arrays_around_scalar(MAX_NESTING - 1).as_bytes()).is_ok());
        assert!(parse(objects_around_scalar(MAX_NESTING - 1).as_bytes()).is_ok());
        assert_eq!(
            parse(arrays_around_scalar(MAX_NESTING).as_bytes())
                .unwrap_err()
                .code(),
            "limit.nesting"
        );
        assert_eq!(
            parse(objects_around_scalar(MAX_NESTING).as_bytes())
                .unwrap_err()
                .code(),
            "limit.nesting"
        );

        // Arrays and objects share the same account: 63 arrays around one empty
        // object are 64 levels, and one more array is 65.
        assert!(parse(arrays_around_object(MAX_NESTING - 1).as_bytes()).is_ok());
        assert_eq!(
            parse(arrays_around_object(MAX_NESTING).as_bytes())
                .unwrap_err()
                .code(),
            "limit.nesting"
        );
    }

    #[test]
    fn unsupported_numbers_need_a_complete_token_boundary() {
        // A byte that could have continued the token makes the number malformed
        // rather than unsupported: the second dot of a double-dot decimal, a
        // repeated exponent, a digit run after an exponent, or a scalar letter.
        for input in [
            "9.5.2", "1.0.0", "1e5e5", "1.0e5.0", "1.0true", "1.0x", "-0x", "1.0-2", "-0-",
        ] {
            let error = parse(input.as_bytes()).unwrap_err();
            assert!(
                error.code().starts_with("syntax."),
                "{input:?} produced {}",
                error.code()
            );
        }
        assert_eq!(code_of("9.5.2"), "syntax.scalar_boundary");
        assert_eq!(parse(b"9.5.2").unwrap_err().offset, 3);

        // A legal boundary leaves the token whole, so the unsupported family is
        // reported: end of input, whitespace, a separator, a terminator and an
        // adjoining container all end a value in one context or another.
        for input in [
            "9.5",
            "9.5 ",
            "9.5\n",
            "-0",
            "-0 ",
            "18446744073709551616",
            "[1.0",
        ] {
            assert!(
                code_of(input).starts_with("unsupported."),
                "{input:?} produced {}",
                code_of(input)
            );
        }
        for input in ["[9.5]", "[9.5,1]", "{\"a\":9.5}", "9.5[0]", "[9.5 ]"] {
            assert_eq!(
                sequence_code_of(input),
                "unsupported.fraction_or_exponent",
                "{input:?}"
            );
        }
        assert_eq!(sequence_code_of("[9.5.2]"), "syntax.scalar_boundary");

        // The predicate behind that check, spelled out.
        for byte in [b' ', b'\t', b'\n', b'\r', b',', b']', b'}', b'{', b'['] {
            assert!(ends_value(byte), "{byte:?} ends a value");
        }
        for byte in [b'.', b'e', b'E', b'+', b'-', b'0', b'9', b'a', b'"', b':'] {
            assert!(!ends_value(byte), "{byte:?} continues a token");
        }
    }

    #[test]
    fn sequence_admits_adjacent_roots() {
        assert_eq!(parse_sequence(b"").unwrap().len(), 0);
        assert_eq!(parse_sequence(b"  \n ").unwrap().len(), 0);
        assert_eq!(parse_sequence(b"1 2").unwrap().len(), 2);
        assert_eq!(parse_sequence(b"{}{}").unwrap().len(), 2);
        assert_eq!(parse_sequence(b"{}[]").unwrap().len(), 2);
        assert_eq!(parse_sequence(b"{}1").unwrap().len(), 2);
        assert_eq!(parse_sequence(b"{}\"x\"").unwrap().len(), 2);
        assert_eq!(parse_sequence(b"[]true").unwrap().len(), 2);
        assert_eq!(parse_sequence(b"{}[1]\n\"x\"").unwrap().len(), 3);

        // The retained root observations: a container is followed by anything.
        for input in [&b"[1][2]"[..], b"[1]true", b"[1]\"x\"", b"[1]1", b"[1]-2"] {
            assert_eq!(parse_sequence(input).unwrap().len(), 2, "{input:?}");
        }
        // A scalar reads first, so an opening container starts the next value.
        assert_eq!(parse_sequence(b"1[2]").unwrap().len(), 2);
        assert_eq!(parse_sequence(b"true[2]").unwrap().len(), 2);
        assert_eq!(parse_sequence(b"1{}").unwrap().len(), 2);

        // Everything else that could have continued a scalar stays malformed.
        assert_eq!(sequence_code_of("1true"), "syntax.scalar_boundary");
        assert_eq!(sequence_code_of("truefalse"), "syntax.scalar_boundary");
        assert_eq!(sequence_code_of("1-2"), "syntax.scalar_boundary");
        assert_eq!(sequence_code_of("null1"), "syntax.scalar_boundary");
        assert_eq!(sequence_code_of("\"a\"\"b\""), "syntax.scalar_boundary");
        assert_eq!(sequence_code_of("01"), "syntax.byte");
        assert_eq!(sequence_code_of("-01"), "syntax.byte");
    }

    #[test]
    fn adjacency_rule_is_explicit() {
        // Containers self-delimit, so any following byte is a new value.
        for &next in b"1\"-t{[" {
            assert!(admits_adjacent_value(ValueEnd::Container, next));
        }
        // A scalar admits only an opening container, never a scalar start.
        assert!(admits_adjacent_value(ValueEnd::Scalar, b'['));
        assert!(admits_adjacent_value(ValueEnd::Scalar, b'{'));
        for &next in b"1\"-tfn9" {
            assert!(!admits_adjacent_value(ValueEnd::Scalar, next), "{next:?}");
        }
    }

    #[test]
    fn prefix_parsing_reports_exact_ranges_and_progress() {
        let input = b"  {\"a\":1} [2]";
        let first = parse_prefix(input, 0).unwrap();
        assert_eq!(first.start, 2);
        assert_eq!(first.end, 9);
        assert_eq!(first.nodes, 2);
        assert!(first.self_delimiting());
        assert_eq!(
            first.value.get("a").unwrap().as_number().unwrap().as_u64(),
            Some(1)
        );

        let second = parse_prefix(input, first.end).unwrap();
        assert_eq!((second.start, second.end), (10, 13));
        assert!(second.self_delimiting());
        assert_eq!(second.value.as_array().unwrap().len(), 1);

        let scalar = parse_prefix(b"7]", 0).unwrap();
        assert_eq!((scalar.start, scalar.end), (0, 1));
        assert!(!scalar.self_delimiting());

        // Every accepted prefix consumes input, so a walk always advances.
        assert!(second.end > first.end);
        assert_eq!(
            parse_prefix(input, input.len()).unwrap_err().code(),
            "syntax.eof"
        );
        assert_eq!(
            parse_prefix(input, input.len() + 1).unwrap_err().code(),
            "syntax.eof"
        );
        assert_eq!(parse_prefix(b"1 ", 1).unwrap_err().code(), "syntax.eof");
    }

    #[test]
    fn errors_are_deterministic_and_self_describing() {
        let error = parse(br#"{"a":1}x"#).unwrap_err();
        assert_eq!(error.code(), "syntax.trailing");
        assert_eq!(
            error.to_string(),
            "json error at byte 7: content after the value [syntax.trailing]"
        );
        assert!(ErrorKind::TooManyNodes.message().contains("250000"));
        assert!(!ErrorKind::UnexpectedByte(0x7f).message().is_empty());
    }
}
