//! Bounded parser for the regular-expression language this build accepts.
//!
//! The parser produces a small tree of [`Node`]s and reports byte spans, so a
//! diagnostic can underline the offending construct. Two kinds of failure are
//! kept apart: constructs that are *malformed* in any dialect (an unclosed
//! group, an unopened group, an inverted range) and forms that are well formed
//! but *refused* by this bounded build (counted or lazy repeats, escapes,
//! negated classes, inline group flags). Both carry a reason and a span; the
//! difference is the wording of the reason.
//!
//! Accepted language:
//!
//! * ordered alternation `a|b` including empty branches, concatenation,
//! * UTF-8 scalar literals and the escapes `\n`, `\r`, `\t` plus an escaped
//!   `[ ] ( ) { } . * + ? ^ $ | - \`,
//! * `.`, `^`, `$`,
//! * positive ASCII classes and ranges, with a leading, trailing or escaped
//!   `-` taken literally,
//! * capturing `( )`, noncapturing `(?: )`, named `(?<name> )` and
//!   `(?P<name> )` groups with distinct ASCII names,
//! * one greedy `?`, `*` or `+` on a nonnullable consuming body.

use std::collections::BTreeMap;

use super::limits::{MAX_CAPTURES, MAX_DEPTH};

/// Counted repetition is refused by this build.
pub const REASON_COUNTED: &str =
    "this build of sd runs no counted repetition; write the repeats out";
/// Lazy repetition is refused by this build.
pub const REASON_LAZY: &str = "this build of sd runs no lazy quantifier; a repeat is greedy";
/// Escape classes are refused by this build.
pub const REASON_ESCAPE: &str = "this build of sd runs no shorthand, property, word-boundary, hexadecimal or Unicode escape; write the bytes it stands for";
/// Negated classes, set operations, POSIX classes and non-ASCII members.
pub const REASON_CLASS: &str = "this build of sd runs only positive ASCII classes and ranges; a negated class, a set operation, a POSIX class and a member outside ASCII are refused";
/// Inline group flags are refused by this build.
pub const REASON_FLAGS: &str = "this build of sd runs no inline group flags; pass -f/--flags instead";
/// A repeat of a body that can match nothing, of an anchor, or a quantifier
/// directly after another repeat is refused.
pub const REASON_REPEAT: &str =
    "this build of sd repeats only a body that consumes and cannot match nothing";
/// Pattern nesting cap.
pub const REASON_DEPTH: &str = "this build of sd nests groups at most 32 deep";
/// Capturing group cap.
pub const REASON_CAPTURES: &str = "this build of sd runs at most 16 capture groups";

/// Punctuation a bounded escape may quote.
const ESCAPABLE: &[u8] = b"[](){}.*+?^$|-\\";

/// How many times a body may repeat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
    /// `?`
    Optional,
    /// `*`
    ZeroOrMore,
    /// `+`
    OneOrMore,
}

/// One parsed expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    /// Matches nothing at all and consumes no bytes.
    Empty,
    /// A literal scalar, held as its own byte encoding.
    Bytes(Vec<u8>),
    /// A positive ASCII class: inclusive ranges.
    Class(Vec<(u8, u8)>),
    /// `.`
    Dot,
    /// `^`
    AssertStart,
    /// `$`
    AssertEnd,
    /// A sequence.
    Concat(Vec<Node>),
    /// An ordered alternation; the first branch wins.
    Alt(Vec<Node>),
    /// A greedy repeat of a nonnullable body.
    Repeat(Box<Node>, Repeat),
    /// A group; the index is the capture slot, `None` for `(?: )`.
    Group(Box<Node>, Option<usize>),
}

/// A parse failure: a reason and the byte span in the pattern that produced it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub reason: String,
    pub span: (usize, usize),
}

impl ParseError {
    fn at(reason: &str, start: usize, end: usize) -> ParseError {
        ParseError {
            reason: reason.to_string(),
            span: (start, end.max(start + 1)),
        }
    }
}

/// A complete parse: the tree, the number of capturing groups and the names
/// that were declared.
pub struct Ast {
    pub node: Node,
    pub groups: usize,
    pub names: BTreeMap<String, usize>,
}

/// Parses `pattern` into an [`Ast`].
pub fn parse(pattern: &[u8]) -> Result<Ast, ParseError> {
    let mut parser = Parser {
        pattern,
        pos: 0,
        groups: 0,
        names: BTreeMap::new(),
    };
    let node = parser.alternation(0)?;
    if parser.pos < pattern.len() {
        // Only `)` can end an alternation early at the top level.
        return Err(ParseError::at("unopened group", parser.pos, parser.pos + 1));
    }
    Ok(Ast {
        node,
        groups: parser.groups,
        names: parser.names,
    })
}

/// True when the expression can match without consuming a byte.
pub fn nullable(node: &Node) -> bool {
    match node {
        Node::Empty | Node::AssertStart | Node::AssertEnd => true,
        Node::Bytes(_) | Node::Class(_) | Node::Dot => false,
        Node::Concat(items) => items.iter().all(nullable),
        Node::Alt(branches) => branches.iter().any(nullable),
        Node::Repeat(_, Repeat::Optional) | Node::Repeat(_, Repeat::ZeroOrMore) => true,
        Node::Repeat(body, Repeat::OneOrMore) => nullable(body),
        Node::Group(body, _) => nullable(body),
    }
}

struct Parser<'a> {
    pattern: &'a [u8],
    pos: usize,
    groups: usize,
    names: BTreeMap<String, usize>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.pattern.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.pattern.get(self.pos + offset).copied()
    }

    fn alternation(&mut self, depth: usize) -> Result<Node, ParseError> {
        let mut branches = vec![self.concat(depth)?];
        while self.peek() == Some(b'|') {
            self.pos += 1;
            branches.push(self.concat(depth)?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().expect("one branch"))
        } else {
            Ok(Node::Alt(branches))
        }
    }

    fn concat(&mut self, depth: usize) -> Result<Node, ParseError> {
        let mut items = Vec::new();
        loop {
            match self.peek() {
                None | Some(b'|') | Some(b')') => break,
                _ => {}
            }
            let atom = self.atom(depth)?;
            items.push(self.quantifier(atom)?);
        }
        match items.len() {
            0 => Ok(Node::Empty),
            1 => Ok(items.pop().expect("one item")),
            _ => Ok(Node::Concat(items)),
        }
    }

    fn atom(&mut self, depth: usize) -> Result<Node, ParseError> {
        let start = self.pos;
        match self.peek() {
            Some(b'*') | Some(b'+') | Some(b'?') => Err(ParseError::at(
                "repetition operator missing expression",
                start,
                start + 1,
            )),
            Some(b'{') if self.counted_span(start).is_some() => Err(ParseError::at(
                "repetition operator missing expression",
                start,
                start + 1,
            )),
            Some(b'(') => self.group(depth),
            Some(b'[') => self.class(),
            Some(b'.') => {
                self.pos += 1;
                Ok(Node::Dot)
            }
            Some(b'^') => {
                self.pos += 1;
                Ok(Node::AssertStart)
            }
            Some(b'$') => {
                self.pos += 1;
                Ok(Node::AssertEnd)
            }
            Some(b'\\') => self.escape(),
            // A brace or bracket with nothing to apply to is an ordinary byte.
            Some(b'{') | Some(b'}') | Some(b']') => {
                self.pos += 1;
                Ok(Node::Bytes(vec![self.pattern[start]]))
            }
            Some(_) => {
                let width = scalar_width(self.pattern, self.pos);
                self.pos += width;
                Ok(Node::Bytes(self.pattern[start..self.pos].to_vec()))
            }
            None => unreachable!("the caller stops at end of pattern"),
        }
    }

    /// Reads at most one quantifier and refuses the forms this build rejects.
    ///
    /// A counted or lazy form keeps its own reason, and every other refusal
    /// underlines the quantifier itself: a repeat of a body that can match
    /// nothing, of an anchor, or a quantifier directly after another repeat.
    fn quantifier(&mut self, atom: Node) -> Result<Node, ParseError> {
        let start = self.pos;
        let kind = match self.peek() {
            Some(b'?') => Repeat::Optional,
            Some(b'*') => Repeat::ZeroOrMore,
            Some(b'+') => Repeat::OneOrMore,
            Some(b'{') => {
                if let Some((from, to)) = self.counted_span(start) {
                    return Err(ParseError::at(REASON_COUNTED, from, to));
                }
                return Ok(atom);
            }
            _ => return Ok(atom),
        };
        self.pos += 1;
        match self.peek() {
            // `*?`, `+?`, `??`: a lazy form.
            Some(b'?') => return Err(ParseError::at(REASON_LAZY, start, self.pos + 1)),
            // A quantifier directly after a repeat repeats a nullable body.
            Some(b'*') | Some(b'+') => {
                return Err(ParseError::at(REASON_REPEAT, self.pos, self.pos + 1))
            }
            _ => {}
        }
        if nullable(&atom) {
            return Err(ParseError::at(REASON_REPEAT, start, start + 1));
        }
        Ok(Node::Repeat(Box::new(atom), kind))
    }

    /// Span of a counted repetition that starts at `at`, if `at` opens one.
    fn counted_span(&self, at: usize) -> Option<(usize, usize)> {
        let mut index = at + 1;
        match self.pattern.get(index) {
            Some(byte) if byte.is_ascii_digit() => {}
            _ => return None,
        }
        while matches!(self.pattern.get(index), Some(byte) if byte.is_ascii_digit()) {
            index += 1;
        }
        if self.pattern.get(index) == Some(&b',') {
            index += 1;
            while matches!(self.pattern.get(index), Some(byte) if byte.is_ascii_digit()) {
                index += 1;
            }
        }
        if self.pattern.get(index) == Some(&b'}') {
            Some((at, index + 1))
        } else {
            Some((at, index))
        }
    }

    fn class(&mut self) -> Result<Node, ParseError> {
        let open = self.pos;
        self.pos += 1;
        if self.peek() == Some(b'^') {
            return Err(ParseError::at(REASON_CLASS, open, open + 2));
        }
        let mut ranges: Vec<(u8, u8)> = Vec::new();
        let mut first = true;
        loop {
            if self.peek().is_none() {
                return Err(ParseError::at("unclosed character class", open, open + 1));
            }
            // A `]` in the first position is a member, everywhere else it ends
            // the class.
            if self.peek() == Some(b']') && !first {
                self.pos += 1;
                break;
            }
            let (low, low_start, _) = self.class_member()?;
            let has_range = self.peek() == Some(b'-')
                && self.peek_at(1).is_some()
                && self.peek_at(1) != Some(b']');
            if has_range {
                if self.peek_at(1) == Some(b'-') {
                    return Err(ParseError::at(REASON_CLASS, self.pos, self.pos + 2));
                }
                self.pos += 1;
                let (high, _, high_end) = self.class_member()?;
                if low > high {
                    return Err(ParseError::at(
                        "invalid character class range, the start must be <= the end",
                        low_start,
                        high_end,
                    ));
                }
                ranges.push((low, high));
            } else {
                ranges.push((low, low));
            }
            if let (Some(left), Some(right)) = (self.peek(), self.peek_at(1)) {
                let set_operation = (left == b'&' && right == b'&')
                    || (left == b'~' && right == b'~')
                    || (left == b'|' && right == b'|');
                if set_operation {
                    return Err(ParseError::at(REASON_CLASS, self.pos, self.pos + 2));
                }
            }
            first = false;
        }
        Ok(Node::Class(ranges))
    }

    /// One class member, returned with the byte span it occupies.
    fn class_member(&mut self) -> Result<(u8, usize, usize), ParseError> {
        let start = self.pos;
        match self.peek() {
            None => Err(ParseError::at("unclosed character class", start, start + 1)),
            Some(b'\\') => {
                let byte = self.class_escape()?;
                Ok((byte, start, self.pos))
            }
            // A nested class is a set operation in this dialect; POSIX classes
            // open the same way, and one caret marks the bracket.
            Some(b'[') => Err(ParseError::at(REASON_CLASS, start, start + 1)),
            Some(byte) if byte < 0x80 => {
                self.pos += 1;
                Ok((byte, start, start + 1))
            }
            // A member outside ASCII is refused at its first byte.
            Some(_) => Err(ParseError::at(REASON_CLASS, start, start + 1)),
        }
    }

    fn class_escape(&mut self) -> Result<u8, ParseError> {
        let start = self.pos;
        self.pos += 1;
        match self.peek() {
            None => Err(ParseError::at(
                "incomplete escape sequence, reached end of pattern prematurely",
                start,
                start + 1,
            )),
            Some(b'n') => {
                self.pos += 1;
                Ok(b'\n')
            }
            Some(b'r') => {
                self.pos += 1;
                Ok(b'\r')
            }
            Some(b't') => {
                self.pos += 1;
                Ok(b'\t')
            }
            Some(byte) if ESCAPABLE.contains(&byte) => {
                self.pos += 1;
                Ok(byte)
            }
            Some(_) => {
                let end = self.escape_end(start);
                Err(ParseError::at(REASON_ESCAPE, start, end))
            }
        }
    }

    fn escape(&mut self) -> Result<Node, ParseError> {
        let start = self.pos;
        self.pos += 1;
        match self.peek() {
            None => Err(ParseError::at(
                "incomplete escape sequence, reached end of pattern prematurely",
                start,
                start + 1,
            )),
            Some(b'n') => {
                self.pos += 1;
                Ok(Node::Bytes(vec![b'\n']))
            }
            Some(b'r') => {
                self.pos += 1;
                Ok(Node::Bytes(vec![b'\r']))
            }
            Some(b't') => {
                self.pos += 1;
                Ok(Node::Bytes(vec![b'\t']))
            }
            Some(byte) if byte.is_ascii_digit() => {
                let mut end = self.pos;
                while matches!(self.pattern.get(end), Some(digit) if digit.is_ascii_digit()) {
                    end += 1;
                }
                Err(ParseError::at("backreferences are not supported", start, end))
            }
            Some(byte) if ESCAPABLE.contains(&byte) => {
                self.pos += 1;
                Ok(Node::Bytes(vec![byte]))
            }
            Some(_) => {
                let end = self.escape_end(start);
                Err(ParseError::at(REASON_ESCAPE, start, end))
            }
        }
    }

    /// Span of an unsupported escape, including a braced suffix when present.
    fn escape_end(&self, start: usize) -> usize {
        let mut end = start + 2;
        if self.pattern.get(start + 2) == Some(&b'{') {
            if let Some(offset) = self.pattern[start + 2..].iter().position(|byte| *byte == b'}') {
                end = start + 2 + offset + 1;
            }
        }
        end.min(self.pattern.len())
    }

    fn group(&mut self, depth: usize) -> Result<Node, ParseError> {
        let open = self.pos;
        self.pos += 1;
        if self.peek() == Some(b'?') {
            let question = self.pos;
            self.pos += 1;
            return match self.peek() {
                Some(b':') => {
                    self.pos += 1;
                    self.enter(depth, self.pos)?;
                    let inner = self.alternation(depth + 1)?;
                    self.expect_close(open)?;
                    Ok(Node::Group(Box::new(inner), None))
                }
                Some(b'=') | Some(b'!') => Err(ParseError::at(
                    "look-around, including look-ahead and look-behind, is not supported",
                    open,
                    self.pos + 1,
                )),
                Some(b'<') => {
                    self.pos += 1;
                    match self.peek() {
                        Some(b'=') | Some(b'!') => Err(ParseError::at(
                            "look-around, including look-ahead and look-behind, is not supported",
                            open,
                            self.pos + 1,
                        )),
                        _ => self.named(depth, open),
                    }
                }
                Some(b'P') => {
                    self.pos += 1;
                    match self.peek() {
                        Some(b'<') => {
                            self.pos += 1;
                            self.named(depth, open)
                        }
                        _ => Err(ParseError::at(
                            "backreferences are not supported",
                            question,
                            self.pos + 1,
                        )),
                    }
                }
                _ => self.flags(depth, open),
            };
        }
        self.enter(depth, self.pos)?;
        let index = self.capture(open)?;
        let inner = self.alternation(depth + 1)?;
        self.expect_close(open)?;
        Ok(Node::Group(Box::new(inner), Some(index)))
    }

    /// Refuses a group opened under the nesting cap.
    ///
    /// `after_prefix` is the first byte the refused group's own prefix does not
    /// cover, which is where the refusal points.
    fn enter(&self, depth: usize, after_prefix: usize) -> Result<(), ParseError> {
        if depth >= MAX_DEPTH {
            return Err(ParseError::at(REASON_DEPTH, after_prefix, after_prefix + 1));
        }
        Ok(())
    }

    /// Reserves the next capture slot, refusing a pattern that opens too many.
    ///
    /// The refusal points at the opening parenthesis of the first excess group.
    fn capture(&mut self, open: usize) -> Result<usize, ParseError> {
        if self.groups >= MAX_CAPTURES {
            return Err(ParseError::at(REASON_CAPTURES, open, open + 1));
        }
        self.groups += 1;
        Ok(self.groups)
    }

    fn named(&mut self, depth: usize, open: usize) -> Result<Node, ParseError> {
        let start = self.pos;
        while let Some(byte) = self.peek() {
            if byte == b'>' {
                break;
            }
            if byte.is_ascii_alphanumeric() || byte == b'_' {
                self.pos += 1;
            } else {
                return Err(ParseError::at(
                    "invalid capture group character",
                    self.pos,
                    self.pos + 1,
                ));
            }
        }
        if self.peek() != Some(b'>') {
            return Err(ParseError::at("unclosed capture group name", open, self.pos));
        }
        let name = &self.pattern[start..self.pos];
        self.pos += 1;
        self.enter(depth, self.pos)?;
        if name.is_empty() {
            return Err(ParseError::at("empty capture group name", start, start + 1));
        }
        if !name[0].is_ascii_alphabetic() && name[0] != b'_' {
            return Err(ParseError::at(
                "invalid capture group character",
                start,
                start + 1,
            ));
        }
        let name = String::from_utf8_lossy(name).into_owned();
        if self.names.contains_key(&name) {
            return Err(ParseError::at(
                "duplicate capture group name",
                start,
                start + name.len(),
            ));
        }
        let index = self.capture(open)?;
        self.names.insert(name, index);
        let inner = self.alternation(depth + 1)?;
        self.expect_close(open)?;
        Ok(Node::Group(Box::new(inner), Some(index)))
    }

    /// Inline group flags: `(?i)`, `(?ms:...)` and friends.
    fn flags(&mut self, _depth: usize, open: usize) -> Result<Node, ParseError> {
        let start = self.pos;
        let mut index = self.pos;
        while let Some(byte) = self.pattern.get(index) {
            if b"imsUxRu-".contains(byte) {
                index += 1;
            } else {
                break;
            }
        }
        if index == start {
            return Err(ParseError::at("unrecognized flag", start, start + 1));
        }
        // The caret covers `(` and `?` and the flag characters, and stops
        // before the `:` or `)` that closes the prefix.
        self.pos = index;
        Err(ParseError::at(REASON_FLAGS, open, index))
    }

    fn expect_close(&mut self, open: usize) -> Result<(), ParseError> {
        if self.peek() == Some(b')') {
            self.pos += 1;
            Ok(())
        } else {
            Err(ParseError::at("unclosed group", open, open + 1))
        }
    }
}

/// Width in bytes of the scalar that starts at `at`.
///
/// The pattern is valid UTF-8 at the command line, so the leading byte alone
/// decides the width; a malformed byte is treated as a one byte literal.
fn scalar_width(pattern: &[u8], at: usize) -> usize {
    match pattern.get(at) {
        Some(0x00..=0x7F) => 1,
        Some(0xC0..=0xDF) => 2,
        Some(0xE0..=0xEF) => 3,
        Some(0xF0..=0xF7) => 4,
        _ => 1,
    }
}
