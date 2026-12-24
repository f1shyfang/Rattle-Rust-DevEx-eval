//! Bounded rendering for the bounded jql crate.
//!
//! Every byte this module emits goes through [`CappedBuf`], which checks the
//! output budget before it grows the buffer. Source values and later synthetic
//! output therefore share one append path and one ceiling, including the framing
//! LF that the transport boundary adds.
//!
//! Forms: compact, two-space pretty (the default), and raw for a root string.
//! Structural rendering reads number literals straight from the source text, so
//! an ordered, duplicate-collapsed document round-trips byte for byte. Sort
//! requests order object keys by decoded text at every level and, because the
//! tree is borrowed rather than copied, sort through a vector of entry indices.

use std::fmt;

use crate::json::{Object, Value};
use crate::json_string::Text;

/// Largest number of output bytes one render may produce, framing LF included.
pub const OUTPUT_CAP: usize = 32 * 1024 * 1024;

/// The byte the transport boundary appends after a rendered value.
pub const FRAME_BYTE: u8 = b'\n';

/// One pretty-print indentation step.
pub const INDENT: &str = "  ";

/// Why rendering stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderError {
    /// Appending would have exceeded the output ceiling.
    OutputTooLarge { limit: usize, attempted: usize },
}

impl RenderError {
    /// Stable, machine-readable identifier for this failure.
    pub fn code(&self) -> &'static str {
        match self {
            RenderError::OutputTooLarge { .. } => "limit.output",
        }
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RenderError::OutputTooLarge { limit, attempted } => write!(
                formatter,
                "output budget exceeded: {attempted} bytes exceeds the {limit} byte cap [{}]",
                self.code()
            ),
        }
    }
}

/// An append-only byte buffer with a hard ceiling checked before every growth.
#[derive(Clone, Debug)]
pub struct CappedBuf {
    bytes: Vec<u8>,
    limit: usize,
}

impl CappedBuf {
    /// An empty buffer with the production ceiling.
    pub fn new() -> Self {
        Self {
            bytes: Vec::new(),
            limit: OUTPUT_CAP,
        }
    }

    /// An empty buffer with a lower ceiling, for tests and nested budgets.
    ///
    /// A limit above [`OUTPUT_CAP`] is clamped to the production ceiling.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit: limit.min(OUTPUT_CAP),
        }
    }

    /// Bytes appended so far.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether nothing has been appended.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// The ceiling this buffer enforces.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Bytes still available before the ceiling.
    pub fn remaining(&self) -> usize {
        self.limit.saturating_sub(self.bytes.len())
    }

    /// The appended bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Consume the buffer and hand back its bytes.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// Check a prospective append against the ceiling before touching the
    /// buffer, so an oversized render never grows memory first.
    fn check(&self, extra: usize) -> Result<(), RenderError> {
        let attempted = match self.bytes.len().checked_add(extra) {
            Some(attempted) => attempted,
            None => {
                return Err(RenderError::OutputTooLarge {
                    limit: self.limit,
                    attempted: usize::MAX,
                });
            }
        };
        if attempted > self.limit {
            return Err(RenderError::OutputTooLarge {
                limit: self.limit,
                attempted,
            });
        }
        Ok(())
    }

    /// Append one byte, or report the ceiling first.
    pub fn push_byte(&mut self, byte: u8) -> Result<(), RenderError> {
        self.check(1)?;
        self.bytes.push(byte);
        Ok(())
    }

    /// Append bytes, or report the ceiling before growing.
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Result<(), RenderError> {
        self.check(bytes.len())?;
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    /// Append text, or report the ceiling before growing.
    pub fn push_str(&mut self, text: &str) -> Result<(), RenderError> {
        self.push_bytes(text.as_bytes())
    }

    /// Append the transport framing LF, counted against the same ceiling.
    pub fn frame(&mut self) -> Result<(), RenderError> {
        self.push_byte(FRAME_BYTE)
    }
}

impl Default for CappedBuf {
    fn default() -> Self {
        CappedBuf::new()
    }
}

/// Which structural form to emit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// No whitespace at all.
    Compact,
    /// Two-space indentation, one entry per line.
    Pretty,
}

/// Rendering controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// Structural form.
    pub mode: Mode,
    /// Sort object keys by decoded text, recursively.
    pub sort_keys: bool,
}

impl Options {
    /// Compact, insertion order.
    pub const COMPACT: Options = Options {
        mode: Mode::Compact,
        sort_keys: false,
    };

    /// Two-space pretty, insertion order; this is the default form.
    pub const PRETTY: Options = Options {
        mode: Mode::Pretty,
        sort_keys: false,
    };

    /// The same options, asking for recursively sorted keys.
    pub fn sorted(self) -> Self {
        Self {
            sort_keys: true,
            ..self
        }
    }
}

impl Default for Options {
    fn default() -> Self {
        Options::PRETTY
    }
}

/// Render one value, using its raw form when the root is a string.
pub fn render(value: &Value<'_>, options: Options) -> Result<CappedBuf, RenderError> {
    let mut buffer = CappedBuf::new();
    match value {
        // A root string prints its decoded contents with no quotes and no
        // escaping; the transport decides whether to frame it.
        Value::String(text) => buffer.push_str(text.as_ref())?,
        other => write_value(other, options, &mut buffer, 0)?,
    }
    Ok(buffer)
}

/// Render one value in structural form into an existing buffer.
///
/// Unlike [`render`] this never unwraps a root string, which is what nested and
/// synthetic output needs.
pub fn render_into(
    value: &Value<'_>,
    options: Options,
    buffer: &mut CappedBuf,
) -> Result<(), RenderError> {
    write_value(value, options, buffer, 0)
}

fn write_value(
    value: &Value<'_>,
    options: Options,
    buffer: &mut CappedBuf,
    depth: usize,
) -> Result<(), RenderError> {
    match value {
        Value::Null => buffer.push_str("null"),
        Value::Bool(true) => buffer.push_str("true"),
        Value::Bool(false) => buffer.push_str("false"),
        Value::Number(number) => buffer.push_str(number.literal()),
        Value::String(text) => write_string(text.as_ref(), buffer),
        Value::Array(items) => write_array(items, options, buffer, depth),
        Value::Object(entries) => write_object(entries, options, buffer, depth),
    }
}

fn write_break(
    buffer: &mut CappedBuf,
    depth: usize,
    mode: Mode,
) -> Result<(), RenderError> {
    match mode {
        Mode::Compact => Ok(()),
        Mode::Pretty => {
            buffer.push_byte(b'\n')?;
            for _ in 0..depth {
                buffer.push_str(INDENT)?;
            }
            Ok(())
        }
    }
}

fn write_array(
    items: &[Value<'_>],
    options: Options,
    buffer: &mut CappedBuf,
    depth: usize,
) -> Result<(), RenderError> {
    if items.is_empty() {
        return buffer.push_str("[]");
    }
    buffer.push_byte(b'[')?;
    for (position, item) in items.iter().enumerate() {
        if position > 0 {
            buffer.push_byte(b',')?;
        }
        write_break(buffer, depth + 1, options.mode)?;
        write_value(item, options, buffer, depth + 1)?;
    }
    write_break(buffer, depth, options.mode)?;
    buffer.push_byte(b']')
}

fn write_object(
    entries: &Object<'_>,
    options: Options,
    buffer: &mut CappedBuf,
    depth: usize,
) -> Result<(), RenderError> {
    if entries.is_empty() {
        return buffer.push_str("{}");
    }
    buffer.push_byte(b'{')?;
    if options.sort_keys {
        // Borrowed indices: sorting never moves or copies an entry.
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by(|left, right| {
            entries[*left].0.as_ref().cmp(entries[*right].0.as_ref())
        });
        for (position, index) in order.iter().enumerate() {
            if position > 0 {
                buffer.push_byte(b',')?;
            }
            write_break(buffer, depth + 1, options.mode)?;
            write_entry(&entries[*index], options, buffer, depth + 1)?;
        }
    } else {
        for (position, entry) in entries.iter().enumerate() {
            if position > 0 {
                buffer.push_byte(b',')?;
            }
            write_break(buffer, depth + 1, options.mode)?;
            write_entry(entry, options, buffer, depth + 1)?;
        }
    }
    write_break(buffer, depth, options.mode)?;
    buffer.push_byte(b'}')
}

fn write_entry(
    entry: &(Text<'_>, Value<'_>),
    options: Options,
    buffer: &mut CappedBuf,
    depth: usize,
) -> Result<(), RenderError> {
    write_string(entry.0.as_ref(), buffer)?;
    buffer.push_byte(b':')?;
    if options.mode == Mode::Pretty {
        buffer.push_byte(b' ')?;
    }
    write_value(&entry.1, options, buffer, depth)
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn write_string(text: &str, buffer: &mut CappedBuf) -> Result<(), RenderError> {
    buffer.push_byte(b'"')?;
    for &byte in text.as_bytes() {
        match byte {
            b'"' => buffer.push_str("\\\"")?,
            b'\\' => buffer.push_str("\\\\")?,
            0x08 => buffer.push_str("\\b")?,
            0x09 => buffer.push_str("\\t")?,
            0x0a => buffer.push_str("\\n")?,
            0x0c => buffer.push_str("\\f")?,
            0x0d => buffer.push_str("\\r")?,
            0x00..=0x1f => {
                buffer.push_str("\\u00")?;
                buffer.push_byte(HEX[(byte >> 4) as usize])?;
                buffer.push_byte(HEX[(byte & 0x0f) as usize])?;
            }
            // Everything else, including non-ASCII UTF-8, is copied verbatim:
            // rendering never normalizes or re-encodes text.
            _ => buffer.push_byte(byte)?,
        }
    }
    buffer.push_byte(b'"')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse;

    fn compact(input: &str) -> String {
        let value = parse(input.as_bytes()).expect("input should parse");
        let rendered = render(&value, Options::COMPACT).expect("render should fit");
        String::from_utf8(rendered.into_bytes()).expect("render should be UTF-8")
    }

    fn pretty(input: &str) -> String {
        let value = parse(input.as_bytes()).expect("input should parse");
        let rendered = render(&value, Options::PRETTY).expect("render should fit");
        String::from_utf8(rendered.into_bytes()).expect("render should be UTF-8")
    }

    #[test]
    fn ceilings_and_defaults_are_pinned() {
        assert_eq!(OUTPUT_CAP, 32 * 1024 * 1024);
        assert_eq!(FRAME_BYTE, b'\n');
        assert_eq!(INDENT, "  ");
        assert_eq!(Options::default(), Options::PRETTY);
        assert_eq!(Options::default().mode, Mode::Pretty);
        assert!(!Options::default().sort_keys);
        assert_eq!(CappedBuf::new().limit(), OUTPUT_CAP);
        assert_eq!(CappedBuf::with_limit(usize::MAX).limit(), OUTPUT_CAP);
    }

    #[test]
    fn compact_render_matches_expected_bytes() {
        assert_eq!(compact("{\"b\":[1,2],\"a\":{\"c\":null}}"), "{\"b\":[1,2],\"a\":{\"c\":null}}");
        assert_eq!(compact("  true  "), "true");
        assert_eq!(
            compact("[18446744073709551615,-9223372036854775808]"),
            "[18446744073709551615,-9223372036854775808]"
        );
    }

    #[test]
    fn pretty_render_uses_two_spaces() {
        assert_eq!(
            pretty("{\"b\":[1,2],\"a\":{\"c\":null}}"),
            "{\n  \"b\": [\n    1,\n    2\n  ],\n  \"a\": {\n    \"c\": null\n  }\n}"
        );
    }

    #[test]
    fn empty_containers_stay_inline() {
        assert_eq!(pretty("{\"a\":[],\"b\":{}}"), "{\n  \"a\": [],\n  \"b\": {}\n}");
        assert_eq!(compact("[[],{}]"), "[[],{}]");
    }

    #[test]
    fn root_string_renders_raw() {
        let value = parse(b"\"a\\\"b\\nc\\u00e9\"").expect("input should parse");
        let rendered = render(&value, Options::default()).expect("render should fit");
        assert_eq!(rendered.as_bytes(), "a\"b\nc\u{00e9}".as_bytes());
    }

    #[test]
    fn structural_render_keeps_the_quotes() {
        let value = parse(b"\"abc\"").expect("input should parse");
        let mut buffer = CappedBuf::new();
        render_into(&value, Options::COMPACT, &mut buffer).expect("render should fit");
        assert_eq!(buffer.as_bytes(), b"\"abc\"");
    }

    #[test]
    fn sorted_rendering_orders_every_level() {
        assert_eq!(
            compact("{\"b\":1,\"a\":{\"z\":2,\"y\":3}}"),
            "{\"b\":1,\"a\":{\"z\":2,\"y\":3}}"
        );
        let value = parse(b"{\"b\":1,\"a\":{\"z\":2,\"y\":3}}").expect("input should parse");
        let rendered = render(&value, Options::COMPACT.sorted()).expect("render should fit");
        assert_eq!(rendered.as_bytes(), b"{\"a\":{\"y\":3,\"z\":2},\"b\":1}");
    }

    #[test]
    fn strings_escape_controls_and_keep_unicode() {
        let value = parse(b"\"a\\\"b\\\\c\\u0000\\u001f\\u00e9\"").expect("input should parse");
        let rendered = render(&value, Options::COMPACT).expect("render should fit");
        // A root string stays raw, so escape through the structural form.
        let mut buffer = CappedBuf::new();
        render_into(&value, Options::COMPACT, &mut buffer).expect("render should fit");
        assert_eq!(buffer.as_bytes(), "\"a\\\"b\\\\c\\u0000\\u001fé\"".as_bytes());
        assert_eq!(rendered.as_bytes(), "a\"b\\c\u{0000}\u{001f}\u{00e9}".as_bytes());
    }

    #[test]
    fn budget_is_checked_before_growth() {
        let mut buffer = CappedBuf::with_limit(4);
        buffer.push_str("abcd").expect("four bytes fit");
        assert_eq!(buffer.remaining(), 0);
        assert_eq!(
            buffer.push_byte(b'\n').unwrap_err(),
            RenderError::OutputTooLarge {
                limit: 4,
                attempted: 5
            }
        );
        assert_eq!(buffer.len(), 4);
        assert_eq!(buffer.as_bytes(), b"abcd");

        let mut small = CappedBuf::with_limit(2);
        assert_eq!(
            small.push_str("abc").unwrap_err(),
            RenderError::OutputTooLarge {
                limit: 2,
                attempted: 3
            }
        );
        assert!(small.is_empty());
        assert_eq!(small.push_bytes(b"abc").unwrap_err().code(), "limit.output");
    }

    #[test]
    fn framing_lf_counts_against_the_budget() {
        let mut buffer = CappedBuf::with_limit(3);
        buffer.push_str("{}").expect("two bytes fit");
        buffer.frame().expect("framing fits with room to spare");
        assert_eq!(buffer.as_bytes(), b"{}\n");

        let mut tight = CappedBuf::with_limit(2);
        tight.push_str("{}").expect("two bytes fit");
        assert_eq!(
            tight.frame().unwrap_err(),
            RenderError::OutputTooLarge {
                limit: 2,
                attempted: 3
            }
        );
        assert_eq!(tight.as_bytes(), b"{}");
    }

    #[test]
    fn render_reports_the_budget_instead_of_truncating() {
        let value = parse(b"[1,2,3]").expect("input should parse");
        let mut buffer = CappedBuf::with_limit(4);
        let error = render_into(&value, Options::COMPACT, &mut buffer).unwrap_err();
        assert_eq!(error.code(), "limit.output");
        assert_eq!(buffer.as_bytes(), b"[1,2");
    }

    #[test]
    fn ordered_duplicate_collapsed_round_trip_is_stable() {
        let source = br#"{"z":7,"a":[true,null,"x\u00e9"],"z":2}"#;
        let value = parse(source).expect("input should parse");
        let compact_first = render(&value, Options::COMPACT).expect("render should fit");
        assert_eq!(
            compact_first.as_bytes(),
            "{\"z\":2,\"a\":[true,null,\"x\u{00e9}\"]}".as_bytes()
        );

        let reparsed = parse(compact_first.as_bytes()).expect("re-render should parse");
        assert_eq!(reparsed, value);
        let compact_second = render(&reparsed, Options::COMPACT).expect("render should fit");
        assert_eq!(compact_first.as_bytes(), compact_second.as_bytes());

        let pretty_first = render(&value, Options::PRETTY).expect("render should fit");
        let pretty_reparsed = parse(pretty_first.as_bytes()).expect("pretty form should parse");
        assert_eq!(pretty_reparsed, value);
        let pretty_second = render(&pretty_reparsed, Options::PRETTY).expect("render should fit");
        assert_eq!(pretty_first.as_bytes(), pretty_second.as_bytes());
    }
}
