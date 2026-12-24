//! Shared JSON string decoding for the bounded jql rewrite.
//!
//! One decoder serves the native parser today and synthetic selection output
//! later. It turns the bytes between a JSON string's two quotes into a [`Text`],
//! borrowing the source slice when the literal holds no escape and allocating
//! only when an escape forces a copy. Decoded characters are copied through
//! byte for byte, so text is never Unicode-normalized.
//!
//! The decoder trusts nothing about its caller: every byte access is
//! bounds-checked and every failure carries the offset that produced it.

use std::borrow::Cow;

/// Decoded string text: borrowed from the source when the literal had no
/// escape, owned when one forced a copy.
pub type Text<'a> = Cow<'a, str>;

/// Why a JSON string token could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StringErrorKind {
    /// The closing quote never arrived.
    Unterminated,
    /// A raw byte below `0x20` appeared inside the string.
    RawControl(u8),
    /// A `\` was followed by a byte that is not a JSON escape.
    InvalidEscape(u8),
    /// A `\u` escape did not name four hex digits.
    InvalidUnicodeEscape,
    /// A `\u` escape held an unpaired UTF-16 surrogate.
    LoneSurrogate(u16),
    /// The bytes inside the string were not valid UTF-8.
    InvalidUtf8,
}

/// A decoding failure together with the byte offset that produced it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StringError {
    pub kind: StringErrorKind,
    pub offset: usize,
}

impl StringError {
    fn at(kind: StringErrorKind, offset: usize) -> Self {
        Self { kind, offset }
    }

    /// Stable, machine-readable identifier for this failure.
    pub fn code(self) -> &'static str {
        match self.kind {
            StringErrorKind::Unterminated => "syntax.unterminated_string",
            StringErrorKind::RawControl(_) => "syntax.raw_control",
            StringErrorKind::InvalidEscape(_) => "syntax.invalid_escape",
            StringErrorKind::InvalidUnicodeEscape => "syntax.invalid_unicode_escape",
            StringErrorKind::LoneSurrogate(_) => "syntax.lone_surrogate",
            StringErrorKind::InvalidUtf8 => "invalid_utf8",
        }
    }
}

/// Decode the JSON string that starts at `start`, the byte just after the
/// opening quote.
///
/// Returns the decoded text and the offset just past the closing quote. The
/// caller owns quote handling, and escape-free literals stay borrowed from
/// `input`.
pub fn decode_string(input: &[u8], start: usize) -> Result<(Text<'_>, usize), StringError> {
    let mut scan = start;
    loop {
        let byte = match input.get(scan) {
            Some(byte) => *byte,
            None => return Err(StringError::at(StringErrorKind::Unterminated, input.len())),
        };
        match byte {
            b'"' => {
                let text = segment(input, start, scan)?;
                return Ok((Cow::Borrowed(text), scan + 1));
            }
            b'\\' => break,
            0x00..=0x1f => {
                return Err(StringError::at(StringErrorKind::RawControl(byte), scan));
            }
            _ => scan += 1,
        }
    }

    // Slow path: an escape forces an owned buffer. `scan` sits on the first
    // backslash, and the text before it is already known to be escape-free.
    let mut owned = String::with_capacity(scan - start + 8);
    owned.push_str(segment(input, start, scan)?);
    let mut cursor = scan;
    let mut segment_start = scan;
    while let Some(byte) = input.get(cursor).copied() {
        match byte {
            b'"' => {
                owned.push_str(segment(input, segment_start, cursor)?);
                return Ok((Cow::Owned(owned), cursor + 1));
            }
            b'\\' => {
                owned.push_str(segment(input, segment_start, cursor)?);
                let escape = match input.get(cursor + 1) {
                    Some(escape) => *escape,
                    None => return Err(StringError::at(StringErrorKind::Unterminated, input.len())),
                };
                cursor += 2;
                match escape {
                    b'"' => owned.push('"'),
                    b'\\' => owned.push('\\'),
                    b'/' => owned.push('/'),
                    b'b' => owned.push('\u{0008}'),
                    b'f' => owned.push('\u{000c}'),
                    b'n' => owned.push('\n'),
                    b'r' => owned.push('\r'),
                    b't' => owned.push('\t'),
                    b'u' => {
                        let (decoded, next) = decode_unicode_escape(input, cursor)?;
                        owned.push(decoded);
                        cursor = next;
                    }
                    other => {
                        return Err(StringError::at(
                            StringErrorKind::InvalidEscape(other),
                            cursor - 1,
                        ));
                    }
                }
                segment_start = cursor;
            }
            0x00..=0x1f => {
                return Err(StringError::at(StringErrorKind::RawControl(byte), cursor));
            }
            _ => cursor += 1,
        }
    }
    Err(StringError::at(StringErrorKind::Unterminated, input.len()))
}

/// Decode one `\u` escape whose first hex digit sits at `start`.
///
/// A high surrogate must be followed immediately by a low surrogate escape;
/// anything else is a lone surrogate and therefore a decode error.
fn decode_unicode_escape(input: &[u8], start: usize) -> Result<(char, usize), StringError> {
    let unit = hex4(input, start)?;
    let after_unit = checked_add(start, 4, input.len())?;
    match unit {
        0xd800..=0xdbff => {
            if input.get(after_unit) != Some(&b'\\') || input.get(after_unit + 1) != Some(&b'u') {
                return Err(StringError::at(StringErrorKind::LoneSurrogate(unit), start));
            }
            let low_at = checked_add(after_unit, 2, input.len())?;
            let low = hex4(input, low_at)?;
            if !(0xdc00..=0xdfff).contains(&low) {
                return Err(StringError::at(StringErrorKind::LoneSurrogate(unit), start));
            }
            let scalar = 0x10000 + (((unit as u32) - 0xd800) << 10 | ((low as u32) - 0xdc00));
            let decoded = char::from_u32(scalar)
                .ok_or_else(|| StringError::at(StringErrorKind::InvalidUnicodeEscape, start))?;
            Ok((decoded, after_unit + 6))
        }
        0xdc00..=0xdfff => Err(StringError::at(StringErrorKind::LoneSurrogate(unit), start)),
        _ => {
            let decoded = char::from_u32(unit as u32)
                .ok_or_else(|| StringError::at(StringErrorKind::InvalidUnicodeEscape, start))?;
            Ok((decoded, after_unit))
        }
    }
}

/// Read exactly four hexadecimal digits at `start`.
fn hex4(input: &[u8], start: usize) -> Result<u16, StringError> {
    let mut value: u16 = 0;
    for step in 0..4 {
        let offset = checked_add(start, step, input.len())?;
        let byte = match input.get(offset) {
            Some(byte) => *byte,
            None => {
                return Err(StringError::at(
                    StringErrorKind::InvalidUnicodeEscape,
                    input.len(),
                ));
            }
        };
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return Err(StringError::at(StringErrorKind::InvalidUnicodeEscape, offset)),
        };
        value = (value << 4) | u16::from(digit);
    }
    Ok(value)
}

/// A checked offset advance: never wraps, never passes `len`.
fn checked_add(start: usize, step: usize, len: usize) -> Result<usize, StringError> {
    match start.checked_add(step) {
        Some(next) if next <= len => Ok(next),
        _ => Err(StringError::at(StringErrorKind::InvalidUnicodeEscape, len)),
    }
}

/// Borrow `input[start..end]` as `&str`, validating UTF-8.
///
/// Boundaries always fall on ASCII bytes (quote, backslash, control), so a
/// valid input stays valid here; the check keeps the function total on its own.
fn segment(input: &[u8], start: usize, end: usize) -> Result<&str, StringError> {
    let bytes = match input.get(start..end) {
        Some(bytes) => bytes,
        None => {
            return Err(StringError::at(
                StringErrorKind::InvalidUtf8,
                input.len().min(start),
            ));
        }
    };
    std::str::from_utf8(bytes)
        .map_err(|error| StringError::at(StringErrorKind::InvalidUtf8, start + error.valid_up_to()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decode a quoted literal handed in whole; decoding starts after the quote.
    fn decode(input: &[u8]) -> (Text<'_>, usize) {
        decode_string(input, 1).expect("input should decode")
    }

    #[test]
    fn escape_free_literal_is_borrowed() {
        let (text, end) = decode(b"\"abc\"tail");
        assert!(matches!(text, Cow::Borrowed("abc")));
        assert_eq!(end, 5);
    }

    #[test]
    fn every_standard_escape_decodes() {
        let (text, end) = decode(r#""\"\\\/\b\f\n\r\t""#.as_bytes());
        assert!(matches!(text, Cow::Owned(_)));
        assert_eq!(text, "\"\\/\u{0008}\u{000c}\n\r\t");
        assert_eq!(end, 18);
    }

    #[test]
    fn paired_surrogates_become_one_scalar() {
        let (text, _) = decode(r#""\ud83d\ude00""#.as_bytes());
        assert_eq!(text, "\u{1f600}");
        let (text, _) = decode(r#""\uD83D\uDE00\u0041""#.as_bytes());
        assert_eq!(text, "\u{1f600}A");
    }

    #[test]
    fn unpaired_surrogates_are_rejected() {
        assert_eq!(
            decode_string(r#""\ud83d""#.as_bytes(), 1).unwrap_err().kind,
            StringErrorKind::LoneSurrogate(0xd83d)
        );
        assert_eq!(
            decode_string(r#""\ude00""#.as_bytes(), 1).unwrap_err().kind,
            StringErrorKind::LoneSurrogate(0xde00)
        );
        assert_eq!(
            decode_string(r#""\ud83d\u0041""#.as_bytes(), 1)
                .unwrap_err()
                .kind,
            StringErrorKind::LoneSurrogate(0xd83d)
        );
    }

    #[test]
    fn raw_control_bytes_are_rejected_at_their_offset() {
        let error = decode_string(b"a\x01b\"", 0).unwrap_err();
        assert_eq!(error.kind, StringErrorKind::RawControl(0x01));
        assert_eq!(error.offset, 1);
        let error = decode_string(b"a\\n\x1fb\"", 0).unwrap_err();
        assert_eq!(error.kind, StringErrorKind::RawControl(0x1f));
        assert_eq!(error.offset, 3);
    }

    #[test]
    fn invalid_escapes_and_hex_are_rejected() {
        assert_eq!(
            decode_string(br#""\q""#, 1).unwrap_err().kind,
            StringErrorKind::InvalidEscape(b'q')
        );
        assert_eq!(
            decode_string(br#""\u12""#, 1).unwrap_err().kind,
            StringErrorKind::InvalidUnicodeEscape
        );
        assert_eq!(
            decode_string(br#""\u12g4""#, 1).unwrap_err().kind,
            StringErrorKind::InvalidUnicodeEscape
        );
    }

    #[test]
    fn unterminated_literals_fail() {
        assert_eq!(
            decode_string(b"abc", 0).unwrap_err().kind,
            StringErrorKind::Unterminated
        );
        assert_eq!(
            decode_string(b"abc\\", 0).unwrap_err().kind,
            StringErrorKind::Unterminated
        );
    }

    #[test]
    fn unicode_is_preserved_without_normalization() {
        // Precomposed "é" and "e" plus combining acute stay distinct sequences.
        let precomposed = decode("\"\u{00e9}\"".as_bytes()).0.into_owned();
        let combining = decode("\"e\u{0301}\"".as_bytes()).0.into_owned();
        assert_eq!(precomposed, "\u{00e9}");
        assert_eq!(combining, "e\u{0301}");
        assert_ne!(precomposed, combining);
    }

    #[test]
    fn decoded_control_characters_are_admitted() {
        let (text, _) = decode(r#""\u0000\u001f""#.as_bytes());
        assert_eq!(text, "\u{0000}\u{001f}");
    }
}
