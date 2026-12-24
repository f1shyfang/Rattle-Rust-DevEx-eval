//! The replacement template: validation, unescaping and one tokenization pass.
//!
//! The order matters and is fixed here:
//!
//! 1. an ambiguous numbered reference such as `$1tail` is refused while the text
//!    is still exactly what the user typed,
//! 2. the text is unescaped (`\n`, `\r`, `\t`, `\\`, `\'`, `\"`; an unknown or
//!    trailing backslash survives, `\x` and `\u` are refused),
//! 3. the unescaped text is tokenized exactly once into literal bytes and group
//!    references.
//!
//! Capture bytes are appended verbatim at replacement time, so nothing inside a
//! capture is ever read as template syntax.

use std::collections::BTreeMap;

use super::limits::MAX_TEMPLATE;

/// Template cap message.
pub const REASON_TEMPLATE: &str = "this build of sd runs replacements up to 16 KiB";

/// One piece of a replacement template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// Literal bytes.
    Text(Vec<u8>),
    /// Capture bytes of a group, group 0 being the whole match.
    Group(usize),
}

/// A validated replacement template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    parts: Vec<Part>,
}

impl Template {
    pub fn parts(&self) -> &[Part] {
        &self.parts
    }
}

/// Compiles `raw` against the groups of a pattern.
pub fn compile(
    raw: &[u8],
    groups: usize,
    names: &BTreeMap<String, usize>,
) -> Result<Template, Vec<u8>> {
    if raw.len() > MAX_TEMPLATE {
        return Err(format!("error: {REASON_TEMPLATE}\n").into_bytes());
    }
    check_ambiguous(raw)?;
    let unescaped = unescape(raw)?;
    Ok(tokenize(&unescaped, groups, names))
}

/// Refuses `$1tail`, where it is unclear whether the text means group 1 followed
/// by `tail` or a group whose name starts with a digit.
fn check_ambiguous(raw: &[u8]) -> Result<(), Vec<u8>> {
    let mut index = 0;
    while index < raw.len() {
        match raw[index] {
            b'\\' => index += 2.min(raw.len() - index),
            b'$' => {
                if raw.get(index + 1) == Some(&b'$') {
                    index += 2;
                    continue;
                }
                let start = index + 1;
                let mut end = start;
                while matches!(raw.get(end), Some(byte) if byte.is_ascii_alphanumeric() || *byte == b'_')
                {
                    end += 1;
                }
                let digits = raw[start..end]
                    .iter()
                    .take_while(|byte| byte.is_ascii_digit())
                    .count();
                if digits > 0 && end > start + digits {
                    return Err(ambiguous_message(raw, index, start, digits, end));
                }
                index = end.max(start);
            }
            _ => index += 1,
        }
    }
    Ok(())
}

fn ambiguous_message(raw: &[u8], dollar: usize, start: usize, digits: usize, end: usize) -> Vec<u8> {
    let group = &raw[start..start + digits];
    let rest = &raw[start + digits..end];
    let mut message = b"error: The numbered capture group `$".to_vec();
    message.extend_from_slice(group);
    message.extend_from_slice(b"` in the replacement text is ambiguous.\n");
    message.extend_from_slice(b"hint: Use curly braces to disambiguate it `${");
    message.extend_from_slice(group);
    message.extend_from_slice(b"}");
    message.extend_from_slice(rest);
    message.extend_from_slice(b"`.\n");
    message.extend_from_slice(raw);
    message.push(b'\n');
    message.extend(std::iter::repeat_n(b' ', dollar + 1));
    message.extend(std::iter::repeat_n(b'^', end - start));
    message.push(b'\n');
    message
}

/// Unescapes the replacement text.
///
/// Unknown escapes and a trailing backslash are preserved byte for byte, so a
/// replacement such as `\q\` comes out unchanged.
fn unescape(raw: &[u8]) -> Result<Vec<u8>, Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        let byte = raw[index];
        if byte != b'\\' {
            out.push(byte);
            index += 1;
            continue;
        }
        match raw.get(index + 1) {
            None => {
                out.push(b'\\');
                index += 1;
            }
            Some(b'n') => {
                out.push(b'\n');
                index += 2;
            }
            Some(b'r') => {
                out.push(b'\r');
                index += 2;
            }
            Some(b't') => {
                out.push(b'\t');
                index += 2;
            }
            Some(b'\\') => {
                out.push(b'\\');
                index += 2;
            }
            Some(b'\'') => {
                out.push(b'\'');
                index += 2;
            }
            Some(b'"') => {
                out.push(b'"');
                index += 2;
            }
            Some(b'x') => return Err(escape_refusal('x')),
            Some(b'u') => return Err(escape_refusal('u')),
            Some(other) => {
                out.push(b'\\');
                out.push(*other);
                index += 2;
            }
        }
    }
    Ok(out)
}

/// The refusal names the escape, and three LF bytes later repeats the two-byte
/// spelling it refuses on a line of its own.
fn escape_refusal(escape: char) -> Vec<u8> {
    format!(
        "error: this build of sd does not unescape `\\{escape}` in a replacement; write the byte itself\n\n\n\\{escape}\n"
    )
    .into_bytes()
}

/// Splits the unescaped text into literal bytes and group references.
///
/// * `$$` is a literal `$`,
/// * `$0` and `$1` read the longest digit run, `${...}` is an exact lookup,
/// * `$name` reads the longest ASCII alphanumeric/underscore run,
/// * a bare `$` or a `$` whose brace never closes falls back to a literal `$`,
/// * a reference to a group the pattern does not have produces nothing.
fn tokenize(bytes: &[u8], groups: usize, names: &BTreeMap<String, usize>) -> Template {
    let mut parts = Vec::new();
    let mut text: Vec<u8> = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'$' {
            text.push(bytes[index]);
            index += 1;
            continue;
        }
        match bytes.get(index + 1) {
            None => {
                text.push(b'$');
                index += 1;
            }
            Some(b'$') => {
                text.push(b'$');
                index += 2;
            }
            Some(b'{') => match bytes[index + 2..].iter().position(|byte| *byte == b'}') {
                Some(offset) => {
                    let name = &bytes[index + 2..index + 2 + offset];
                    if let Some(group) = lookup(name, groups, names) {
                        flush(&mut parts, &mut text);
                        parts.push(Part::Group(group));
                    }
                    index = index + 2 + offset + 1;
                }
                None => {
                    text.push(b'$');
                    index += 1;
                }
            },
            Some(byte) if byte.is_ascii_digit() => {
                let start = index + 1;
                let mut end = start;
                while matches!(bytes.get(end), Some(digit) if digit.is_ascii_digit()) {
                    end += 1;
                }
                if let Some(group) = lookup(&bytes[start..end], groups, names) {
                    flush(&mut parts, &mut text);
                    parts.push(Part::Group(group));
                }
                index = end;
            }
            Some(byte) if byte.is_ascii_alphabetic() || *byte == b'_' => {
                let start = index + 1;
                let mut end = start;
                while matches!(bytes.get(end), Some(byte) if byte.is_ascii_alphanumeric() || *byte == b'_')
                {
                    end += 1;
                }
                if let Some(group) = lookup(&bytes[start..end], groups, names) {
                    flush(&mut parts, &mut text);
                    parts.push(Part::Group(group));
                }
                index = end;
            }
            Some(_) => {
                text.push(b'$');
                index += 1;
            }
        }
    }
    flush(&mut parts, &mut text);
    Template { parts }
}

fn flush(parts: &mut Vec<Part>, text: &mut Vec<u8>) {
    if !text.is_empty() {
        parts.push(Part::Text(std::mem::take(text)));
    }
}

/// Resolves a braced or unbraced reference exactly once.
fn lookup(name: &[u8], groups: usize, names: &BTreeMap<String, usize>) -> Option<usize> {
    if name.is_empty() {
        return None;
    }
    if name.iter().all(|byte| byte.is_ascii_digit()) {
        let text = std::str::from_utf8(name).ok()?;
        let index = text.parse::<usize>().ok()?;
        if index <= groups {
            Some(index)
        } else {
            None
        }
    } else {
        names
            .get(&String::from_utf8_lossy(name).into_owned())
            .copied()
    }
}
