//! Pure literal byte-string replacement.
//!
//! This module performs no I/O: every function maps an input byte slice to an
//! output buffer and reports how many matches were replaced. Keeping the
//! matching rules here means the streaming code in `main` only decides *what*
//! bytes to hand over, never *how* they are matched.
//!
//! Matching rules:
//!
//! * `find` is matched as an exact byte string, scanned left to right.
//! * A match consumes its own bytes, so matches never overlap and the
//!   replacement text itself is never re-scanned.
//! * `replacement` may be empty, which deletes the match, and may contain
//!   `find`, which does not cause any further replacement.
//! * An empty `find` matches every byte boundary, including the boundary before
//!   the first byte and the boundary after the last byte. Because at least one
//!   input byte is copied between two such matches, the scan always makes
//!   progress and terminates.
//! * `limit` counts replacements; `0` means unlimited.
//!
//! Everything is byte oriented: CR, LF, NUL and malformed UTF-8 are ordinary
//! bytes that are copied through untouched.

/// Appends the result of replacing matches in `input` onto `out`.
///
/// Returns the number of replacements performed.
///
/// `out` is appended to rather than cleared, so callers may reuse a single
/// buffer across many calls.
pub fn replace_into(
    out: &mut Vec<u8>,
    input: &[u8],
    find: &[u8],
    replacement: &[u8],
    limit: u64,
) -> u64 {
    let unlimited = limit == 0;
    let mut count: u64 = 0;

    if find.is_empty() {
        let mut rest = input;
        loop {
            if !unlimited && count == limit {
                out.extend_from_slice(rest);
                return count;
            }
            out.extend_from_slice(replacement);
            count += 1;
            match rest.split_first() {
                // Copy one byte before the next boundary so the scan advances.
                Some((first, tail)) => {
                    out.push(*first);
                    rest = tail;
                }
                // The trailing boundary after the last byte has been handled.
                None => return count,
            }
        }
    }

    let mut index = 0;
    while index < input.len() {
        if !unlimited && count == limit {
            out.extend_from_slice(&input[index..]);
            return count;
        }
        if input[index..].starts_with(find) {
            out.extend_from_slice(replacement);
            count += 1;
            index += find.len();
        } else {
            out.push(input[index]);
            index += 1;
        }
    }
    count
}

/// Replaces matches in `input` and returns a fresh output buffer.
///
/// The command line appends into a reused buffer via `replace_into`; this
/// wrapper stays as the readable entry point used by the tests.
#[cfg_attr(not(test), allow(dead_code))]
pub fn replace(input: &[u8], find: &[u8], replacement: &[u8], limit: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    replace_into(&mut out, input, find, replacement, limit);
    out
}

#[cfg(test)]
mod tests {
    use super::{replace, replace_into};

    fn run(input: &[u8], find: &[u8], replacement: &[u8]) -> Vec<u8> {
        replace(input, find, replacement, 0)
    }

    #[test]
    fn replaces_every_occurrence() {
        assert_eq!(run(b"aaaa", b"aa", b"X"), b"XX");
        assert_eq!(run(b"banana", b"an", b"-"), b"b--a");
    }

    #[test]
    fn no_match_leaves_input_untouched() {
        assert_eq!(run(b"abc", b"z", b"Y"), b"abc");
        assert_eq!(run(b"abc", b"abcd", b"Y"), b"abc");
    }

    #[test]
    fn matches_do_not_overlap() {
        // "aaa" holds one non-overlapping "aa", the leftover "a" stays.
        assert_eq!(run(b"aaa", b"aa", b"X"), b"Xa");
        assert_eq!(run(b"ababa", b"aba", b"X"), b"Xba");
    }

    #[test]
    fn replacement_is_not_rescanned() {
        assert_eq!(run(b"aa", b"a", b"aa"), b"aaaa");
        assert_eq!(run(b"xy", b"x", b"xy"), b"xyy");
    }

    #[test]
    fn empty_replacement_deletes() {
        assert_eq!(run(b"axbxc", b"x", b""), b"abc");
        assert_eq!(run(b"xxx", b"x", b""), b"");
    }

    #[test]
    fn empty_find_matches_every_boundary() {
        assert_eq!(run(b"ab", b"", b"-"), b"-a-b-");
        assert_eq!(run(b"", b"", b"-"), b"-");
        assert_eq!(run(b"a", b"", b""), b"a");
        assert_eq!(run(b"abcd", b"", b""), b"abcd");
    }

    #[test]
    fn empty_find_respects_limit() {
        assert_eq!(replace(b"ab", b"", b"-", 1), b"-ab");
        assert_eq!(replace(b"ab", b"", b"-", 2), b"-a-b");
        assert_eq!(replace(b"ab", b"", b"-", 3), b"-a-b-");
        // A limit past the number of boundaries is not an error.
        assert_eq!(replace(b"ab", b"", b"-", 99), b"-a-b-");
    }

    #[test]
    fn limit_counts_replacements() {
        assert_eq!(replace(b"aaaa", b"a", b"X", 1), b"Xaaa");
        assert_eq!(replace(b"aaaa", b"a", b"X", 2), b"XXaa");
        assert_eq!(replace(b"aaaa", b"a", b"X", 4), b"XXXX");
        // Zero means unlimited.
        assert_eq!(replace(b"aaaa", b"a", b"X", 0), b"XXXX");
    }

    #[test]
    fn limit_stops_before_matching_remaining_text() {
        assert_eq!(replace(b"ababab", b"ab", b"Z", 2), b"ZZab");
    }

    #[test]
    fn empty_input_is_preserved() {
        assert_eq!(run(b"", b"a", b"X"), b"");
        assert_eq!(run(b"", b"a", b""), b"");
    }

    #[test]
    fn malformed_utf8_and_nul_bytes_are_preserved() {
        let input = [0xff, b'a', 0x00, 0xfe, b'a'];
        assert_eq!(run(&input, b"a", b"X"), vec![0xff, b'X', 0x00, 0xfe, b'X']);
        assert_eq!(run(&input, b"", b""), input);
    }

    #[test]
    fn line_endings_are_plain_bytes() {
        // CR is an ordinary byte: only the LF separates lines upstream.
        assert_eq!(run(b"a\r\n", b"a", b"b"), b"b\r\n");
        assert_eq!(run(b"a\r\n", b"\r\n", b"\n"), b"a\n");
    }

    #[test]
    fn count_is_reported() {
        let mut out = Vec::new();
        assert_eq!(replace_into(&mut out, b"aaaa", b"a", b"X", 0), 4);
        assert_eq!(out, b"XXXX");

        out.clear();
        assert_eq!(replace_into(&mut out, b"aaaa", b"a", b"X", 3), 3);
        assert_eq!(out, b"XXXa");

        out.clear();
        assert_eq!(replace_into(&mut out, b"ab", b"", b"-", 0), 3);
        assert_eq!(out, b"-a-b-");
    }

    #[test]
    fn output_is_appended_not_reset() {
        let mut out = b"keep".to_vec();
        replace_into(&mut out, b"ab", b"a", b"X", 0);
        assert_eq!(out, b"keepXb");
    }

    #[test]
    fn binary_needles_work() {
        let input = [0x00, 0x01, 0x00, 0x01, 0x02];
        assert_eq!(run(&input, &[0x00, 0x01], b"\xff"), vec![0xff, 0xff, 0x02]);
    }
}
