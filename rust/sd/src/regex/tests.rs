//! Tests for the bounded regular-expression stage.
//!
//! Three groups live here: the black-box behaviour recorded for this stage, an
//! exhaustive comparison against a tiny reference matcher, and the cap and fuel
//! boundaries.

use std::collections::BTreeMap;

use super::compile::{self, Inst};
use super::limits;
use super::parse::{self, Node, Repeat};
use super::template;
use super::vm::{self, Vm};
use super::{parse_flags, Options, Regex};

fn compile_regex(pattern: &str) -> Regex {
    Regex::compile(pattern.as_bytes(), Options::default()).expect("the pattern compiles")
}

fn compile_with(pattern: &str, options: Options) -> Regex {
    Regex::compile(pattern.as_bytes(), options).expect("the pattern compiles")
}

/// Replaces every match, panicking on a limit error.
fn run(pattern: &str, replacement: &str, input: &[u8]) -> Vec<u8> {
    run_with(pattern, replacement, input, Options::default(), 0)
}

fn run_with(
    pattern: &str,
    replacement: &str,
    input: &[u8],
    options: Options,
    limit: u64,
) -> Vec<u8> {
    let regex = compile_with(pattern, options);
    let template = regex.template(replacement.as_bytes()).expect("the template");
    let mut out = Vec::new();
    regex
        .replace_into(&mut out, input, &template, limit)
        .expect("the search fits the budget");
    out
}

fn error(pattern: &str, replacement: &str) -> String {
    let regex = match Regex::compile(pattern.as_bytes(), Options::default()) {
        Ok(regex) => regex,
        Err(message) => return String::from_utf8(message).expect("ASCII diagnostic"),
    };
    match regex.template(replacement.as_bytes()) {
        Ok(_) => String::new(),
        Err(message) => String::from_utf8(message).expect("ASCII diagnostic"),
    }
}

// ---------------------------------------------------------------------------
// Recorded behaviour
// ---------------------------------------------------------------------------

#[test]
fn ordered_alternation_takes_the_first_branch() {
    assert_eq!(run("(a|ab)", "#", b"ab"), b"#b");
    assert_eq!(run("a|ab", "#", b"ab"), b"#b");
    // An empty branch is allowed and matches before the other branch.
    assert_eq!(run("a|", "#", b"ab"), b"#b#");
    assert_eq!(run("|a", "#", b"ab"), b"#a#b#");
}

#[test]
fn suffix_fallback_retries_the_shorter_branch() {
    assert_eq!(run("(ab|a)b", "<$1>", b"ab\n"), b"<a>\n");
    assert_eq!(run("(a+)a", "<$1>", b"aaa\n"), b"<aa>\n");
}

#[test]
fn repeated_capture_keeps_the_last_participating_iteration() {
    assert_eq!(run("((a)?b)+", "<$1,$2>", b"abb\n"), b"<b,a>\n");
    // A second iteration of the same shape leaves both groups on "ab".
    assert_eq!(run("((a)?b)+", "<$1,$2>", b"abab"), b"<ab,a>");
}

#[test]
fn empty_pattern_matches_inside_utf8_without_skipping_bytes() {
    let input = b"a\xff\xc3\xa9";
    assert_eq!(run("", "_", input), b"_a_\xff_\xc3_\xa9_");
    // The unit itself yields one empty match; line mode never hands an empty
    // unit to the matcher, so empty stdin still produces no output.
    assert_eq!(run("", "_", b""), b"_");
}

#[test]
fn star_is_greedy_and_does_not_repeat_at_the_previous_end() {
    assert_eq!(run("a*", "X", b"a"), b"X");
    assert_eq!(run("a*", "X", b"ab"), b"XbX");
    assert_eq!(run("a*", "X", b"b"), b"XbX");
    // The empty match at the very end of the unit is a match too.
    assert_eq!(run("a*", "X", b"a\n"), b"X\nX");
}

#[test]
fn dot_and_anchors_follow_the_flags() {
    let ms = parse_flags(b"ms").expect("valid flags");
    let ems = parse_flags(b"ems").expect("valid flags");
    assert_eq!(run_with("^.$", "X", b"a\nb", ms, 0), b"X\nX");
    assert_eq!(run_with("^.$", "X", b"a\nb", ems, 0), b"a\nb");
    // dotall alone keeps `.` away from LF only when multiline is off.
    let s = parse_flags(b"s").expect("valid flags");
    assert_eq!(run_with(".", "X", b"a\nb", s, 0), b"XXX");
    // `.` without dotall never matches LF.
    assert_eq!(run(".", "X", b"a\nb"), b"X\nX");
    // `$` is line aware by default, so it only sees the end of a unit.
    assert_eq!(run("a$", "X", b"a\na"), b"X\nX");
    assert_eq!(run("^a", "X", b"a\na"), b"X\nX");
}

#[test]
fn dot_refuses_malformed_bytes() {
    // One lone continuation byte, one truncated sequence, one overlong form.
    let input = b"\x80a\xc3\xe0\x80\x80";
    // A lone continuation byte, a truncated sequence and an overlong form all
    // stay untouched; only the readable `a` is consumed.
    assert_eq!(run(".", "X", input), b"\x80X\xc3\xe0\x80\x80");
    assert_eq!(run(".+", "X", b"\xc3\xa9"), b"X");
}

#[test]
fn named_and_numbered_groups_are_addressable() {
    assert_eq!(
        run("(?<lead>a)(b)?", "${lead}-$2-$$-$0", b"a\n"),
        b"a--$-a\n"
    );
    assert_eq!(
        run("(?P<lead>a)(b)?", "${lead}-$2-$$-$0", b"ab"),
        b"a-b-$-ab"
    );
    // An unknown group and a group that did not participate are empty.
    assert_eq!(run("(a)", "<$1$2$9>", b"a"), b"<a>");
    // A braced name is looked up exactly, so it is unknown here.
    assert_eq!(run("a", "${1tail}", b"a\n"), b"\n");
    // A bare dollar and an unclosed brace stay literal.
    assert_eq!(run("a", "$ $", b"a"), b"$ $");
    assert_eq!(run("a", "$", b"a"), b"$");
    assert_eq!(run("a", "${", b"a"), b"${");
}

#[test]
fn replacement_escapes_are_unescaped_or_preserved() {
    assert_eq!(run("a", "\\n\\r\\t\\\\\\'\\\"", b"a"), b"\n\r\t\\'\"");
    assert_eq!(run("a", "\\q\\", b"a\n"), b"\\q\\\n");
    assert_eq!(
        error("a", "\\x41"),
        "error: this build of sd does not unescape `\\x` in a replacement; write the byte itself\n\n\n\\x\n"
    );
    assert_eq!(
        error("a", "\\u{41}"),
        "error: this build of sd does not unescape `\\u` in a replacement; write the byte itself\n\n\n\\u\n"
    );
    // An escaped backslash is not an escape introducer.
    assert_eq!(run("a", "\\\\x", b"a"), b"\\x");
}

#[test]
fn ambiguous_numbered_reference_is_refused() {
    assert_eq!(
        error("a", "$1tail"),
        "error: The numbered capture group `$1` in the replacement text is ambiguous.\nhint: Use curly braces to disambiguate it `${1}tail`.\n$1tail\n ^^^^^\n"
    );
    // A braced reference is exact, so it is not ambiguous.
    assert_eq!(error("a", "${1}tail"), "");
    // A plain reference is fine.
    assert_eq!(error("(a)", "x$1"), "");
}

#[test]
fn template_cap_applies_before_unescaping() {
    let template = "x".repeat(limits::MAX_TEMPLATE);
    assert_eq!(error("a", &template), "");
    let over = "x".repeat(limits::MAX_TEMPLATE + 1);
    assert_eq!(
        error("a", &over),
        "error: this build of sd runs replacements up to 16 KiB\n"
    );
}

// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------

fn compile_error(pattern: &str) -> String {
    match Regex::compile(pattern.as_bytes(), Options::default()) {
        Ok(_) => panic!("expected {pattern:?} to be refused"),
        Err(message) => String::from_utf8(message).expect("ASCII diagnostic"),
    }
}

/// The report shape every pattern refusal uses: the original pattern, `carets`
/// carets at byte `column` and the reason.
fn report(pattern: &str, column: usize, carets: usize, reason: &str) -> String {
    format!(
        "error: invalid regex regex parse error:\n    {pattern}\n    {}{}\nerror: {reason}\n",
        " ".repeat(column),
        "^".repeat(carets)
    )
}

#[test]
fn malformed_syntax_matches_the_ordinary_shape() {
    assert_eq!(
        compile_error("("),
        "error: invalid regex regex parse error:\n    (\n    ^\nerror: unclosed group\n"
    );
    assert_eq!(
        compile_error("abc)"),
        "error: invalid regex regex parse error:\n    abc)\n       ^\nerror: unopened group\n"
    );
    assert_eq!(
        compile_error("a[bc"),
        "error: invalid regex regex parse error:\n    a[bc\n     ^\nerror: unclosed character class\n"
    );
    assert_eq!(
        compile_error("[z-a]"),
        "error: invalid regex regex parse error:\n    [z-a]\n     ^^^\nerror: invalid character class range, the start must be <= the end\n"
    );
    assert_eq!(
        compile_error("*a"),
        "error: invalid regex regex parse error:\n    *a\n    ^\nerror: repetition operator missing expression\n"
    );
    assert_eq!(
        compile_error("a\\"),
        "error: invalid regex regex parse error:\n    a\\\n     ^\nerror: incomplete escape sequence, reached end of pattern prematurely\n"
    );
    assert_eq!(
        compile_error("(?<x>a)(?<x>b)"),
        "error: invalid regex regex parse error:\n    (?<x>a)(?<x>b)\n              ^\nerror: duplicate capture group name\n"
    );
}

#[test]
fn lookaround_and_backreferences_use_the_ordinary_shape() {
    assert_eq!(
        compile_error("(?=a)"),
        "error: invalid regex regex parse error:\n    (?=a)\n    ^^^\nerror: look-around, including look-ahead and look-behind, is not supported\n"
    );
    assert_eq!(
        compile_error("(?<=a)b"),
        "error: invalid regex regex parse error:\n    (?<=a)b\n    ^^^^\nerror: look-around, including look-ahead and look-behind, is not supported\n"
    );
    assert_eq!(
        compile_error("(a)\\1"),
        "error: invalid regex regex parse error:\n    (a)\\1\n       ^^\nerror: backreferences are not supported\n"
    );
}

#[test]
fn bounded_refusals_name_the_reason_and_underline_the_construct() {
    let class = "this build of sd runs only positive ASCII classes and ranges; a negated class, a set operation, a POSIX class and a member outside ASCII are refused";
    let repeat = "this build of sd repeats only a body that consumes and cannot match nothing";
    for (pattern, column, carets, reason) in [
        (
            "a{2}",
            1,
            3,
            "this build of sd runs no counted repetition; write the repeats out",
        ),
        (
            "a+?",
            1,
            2,
            "this build of sd runs no lazy quantifier; a repeat is greedy",
        ),
        (
            "\\d+",
            0,
            2,
            "this build of sd runs no shorthand, property, word-boundary, hexadecimal or Unicode escape; write the bytes it stands for",
        ),
        // A negated class keeps its two caret prefix; a POSIX bracket and a
        // member outside ASCII are refused under one caret each.
        ("[^a]", 0, 2, class),
        ("[é]", 1, 1, class),
        ("[[:alpha:]]", 1, 1, class),
        // The inline flag prefix is underlined up to its delimiter.
        (
            "(?i)a",
            0,
            3,
            "this build of sd runs no inline group flags; pass -f/--flags instead",
        ),
        (
            "(?ms:a)",
            0,
            4,
            "this build of sd runs no inline group flags; pass -f/--flags instead",
        ),
        // A repeat carries only a body that consumes bytes, and the caret sits
        // on the quantifier itself.
        ("(a*)*", 4, 1, repeat),
        ("^*", 1, 1, repeat),
        ("a*+", 2, 1, repeat),
    ] {
        assert_eq!(
            compile_error(pattern),
            report(pattern, column, carets, reason),
            "pattern {pattern:?}"
        );
    }
}

#[test]
fn accepted_language_compiles() {
    for pattern in [
        "",
        "a",
        "ab|cd",
        "a|",
        "|a",
        "(a|ab)c",
        "()",
        "(?:a)",
        "(?<name>a)",
        "(?P<name_1>a)",
        ".",
        "^$",
        "[abc]",
        "[a-z0-9_]",
        "[-a]",
        "[a-]",
        "[\\-]",
        "[\\]]",
        "[]]",
        "a?",
        "a*",
        "a+",
        "(a+)+",
        "(ab)*c",
        "\\.\\*\\+\\?\\(\\)\\[\\]\\{\\}\\^\\$\\|\\-\\\\",
        "\\n\\r\\t",
        "\u{e9}+",
    ] {
        Regex::compile(pattern.as_bytes(), Options::default())
            .unwrap_or_else(|message| panic!("{pattern:?}: {message:?}"));
    }
}

#[test]
fn flag_bytes_are_validated_with_their_index() {
    assert_eq!(
        String::from_utf8(parse_flags(b"i").expect_err("refused")).expect("ASCII"),
        "error: invalid regex flags `i`: this build of sd runs `c`, `e`, `m` and `s` only, and byte 0 is not one of them\n"
    );
    assert_eq!(
        String::from_utf8(parse_flags(b"cx").expect_err("refused")).expect("ASCII"),
        "error: invalid regex flags `cx`: this build of sd runs `c`, `e`, `m` and `s` only, and byte 1 is not one of them\n"
    );
    assert_eq!(
        String::from_utf8(parse_flags(b"w").expect_err("refused")).expect("ASCII"),
        "error: invalid regex flags `w`: this build of sd runs `c`, `e`, `m` and `s` only, and byte 0 is not one of them\n"
    );
}

#[test]
fn flag_bytes_select_matching() {
    assert_eq!(parse_flags(b"").expect("valid"), Options::default());
    assert_eq!(parse_flags(b"c").expect("valid"), Options::default());
    assert_eq!(
        parse_flags(b"e").expect("valid"),
        Options {
            dotall: false,
            multiline: false
        }
    );
    assert_eq!(
        parse_flags(b"s").expect("valid"),
        Options {
            dotall: true,
            multiline: false
        }
    );
    assert_eq!(
        parse_flags(b"ms").expect("valid"),
        Options {
            dotall: true,
            multiline: true
        }
    );
    assert_eq!(
        parse_flags(b"ems").expect("valid"),
        Options {
            dotall: true,
            multiline: false
        }
    );
    // A repeat inside one value is allowed.
    assert_eq!(parse_flags(b"mmss").expect("valid"), parse_flags(b"ms").expect("valid"));
}

// ---------------------------------------------------------------------------
// Caps and fuel
// ---------------------------------------------------------------------------

#[test]
fn pattern_cap_is_inclusive() {
    // 4096 literal bytes fit the pattern cap but not the instruction cap, whose
    // caret sits one byte past the last pattern byte.
    let at_cap = "a".repeat(limits::MAX_PATTERN);
    assert_eq!(
        compile_error(&at_cap),
        report(
            &at_cap,
            at_cap.len(),
            1,
            "this build of sd runs patterns up to 512 instructions"
        )
    );
    // The pattern cap points at byte 0 and still prints the original pattern.
    let over = "a".repeat(limits::MAX_PATTERN + 1);
    assert_eq!(
        compile_error(&over),
        report(&over, 0, 1, "this build of sd runs patterns up to 4 KiB")
    );
}

#[test]
fn instruction_cap_is_inclusive() {
    // N literal bytes + Save(1) + Match; group 0's start needs no instruction.
    let fits = "a".repeat(limits::MAX_INSTRS - 2);
    Regex::compile(fits.as_bytes(), Options::default()).expect("510 literals fit");
    let over = "a".repeat(limits::MAX_INSTRS - 1);
    assert_eq!(
        compile_error(&over),
        report(
            &over,
            over.len(),
            1,
            "this build of sd runs patterns up to 512 instructions"
        )
    );
}

#[test]
fn depth_and_capture_caps_are_inclusive() {
    let nested = |depth: usize| format!("{}a{}", "(?:".repeat(depth), ")".repeat(depth));
    Regex::compile(nested(limits::MAX_DEPTH).as_bytes(), Options::default()).expect("32 deep");
    let deep = nested(limits::MAX_DEPTH + 1);
    // The caret sits on the first byte the refused `(?:` does not cover.
    assert_eq!(
        compile_error(&deep),
        report(
            &deep,
            3 * limits::MAX_DEPTH + 3,
            1,
            "this build of sd nests groups at most 32 deep"
        )
    );

    let captured = |count: usize| "(a)".repeat(count);
    Regex::compile(captured(limits::MAX_CAPTURES).as_bytes(), Options::default())
        .expect("16 captures");
    let excess = captured(limits::MAX_CAPTURES + 1);
    // The caret sits on the opening parenthesis of the first excess capture.
    assert_eq!(
        compile_error(&excess),
        report(
            &excess,
            3 * limits::MAX_CAPTURES,
            1,
            "this build of sd runs at most 16 capture groups"
        )
    );
}

#[test]
fn unit_cap_is_checked_before_the_search() {
    let regex = compile_regex("a");
    let template = regex.template(b"X").expect("template");
    let input = vec![b'a'; limits::MAX_UNIT + 1];
    let mut out = Vec::new();
    assert_eq!(
        String::from_utf8(regex.replace_into(&mut out, &input, &template, 0).expect_err("refused"))
            .expect("ASCII"),
        super::UNIT_LIMIT
    );
    assert!(out.is_empty(), "nothing is written before the refusal");
}

#[test]
fn fuel_is_charged_and_bounded() {
    let regex = compile_regex("a*");
    let template = regex.template(b"X").expect("template");
    let mut out = Vec::new();
    assert_eq!(
        String::from_utf8(
            regex
                .replace_into_with_fuel(&mut out, b"aaaaaaaaaa", &template, 0, 10)
                .expect_err("refused")
        )
        .expect("ASCII"),
        super::FUEL_LIMIT
    );
    // The same unit succeeds with the ordinary budget.
    let mut out = Vec::new();
    assert_eq!(
        regex
            .replace_into(&mut out, b"aaaaaaaaaa", &template, 0)
            .expect("fits"),
        1
    );
    assert_eq!(out, b"X");
}

#[test]
fn replacement_limit_counts_matches() {
    assert_eq!(run_with("a", "X", b"aaaa", Options::default(), 2), b"XXaa");
    assert_eq!(run_with("", "-", b"ab", Options::default(), 2), b"-a-b");
}

// ---------------------------------------------------------------------------
// Exhaustive comparison against a reference matcher
// ---------------------------------------------------------------------------

const MULTILINE: bool = true;
const DOTALL: bool = false;

type Capture = Option<(usize, usize)>;
type Continuation<'a> = &'a mut dyn FnMut(usize, Vec<Capture>) -> Option<Vec<Capture>>;

fn bytes(text: &str) -> Node {
    Node::Bytes(text.as_bytes().to_vec())
}

fn concat(items: Vec<Node>) -> Node {
    Node::Concat(items)
}

fn alt(items: Vec<Node>) -> Node {
    Node::Alt(items)
}

fn group(index: usize, body: Node) -> Node {
    Node::Group(Box::new(body), Some(index))
}

fn reference(node: &Node, input: &[u8], pos: usize, caps: Vec<Capture>, cont: Continuation) -> Option<Vec<Capture>> {
    match node {
        Node::Empty => cont(pos, caps),
        Node::Bytes(bytes) => {
            if input.len() >= pos + bytes.len() && input[pos..pos + bytes.len()] == bytes[..] {
                cont(pos + bytes.len(), caps)
            } else {
                None
            }
        }
        Node::Class(ranges) => match input.get(pos) {
            Some(byte) if ranges.iter().any(|(low, high)| byte >= low && byte <= high) => {
                cont(pos + 1, caps)
            }
            _ => None,
        },
        Node::Dot => match vm::scalar_width(input, pos, DOTALL) {
            Some(width) => cont(pos + width, caps),
            None => None,
        },
        Node::AssertStart => {
            if pos == 0 || (MULTILINE && input.get(pos - 1) == Some(&b'\n')) {
                cont(pos, caps)
            } else {
                None
            }
        }
        Node::AssertEnd => {
            if pos == input.len() || (MULTILINE && input.get(pos) == Some(&b'\n')) {
                cont(pos, caps)
            } else {
                None
            }
        }
        Node::Concat(items) => reference_concat(items, input, pos, caps, cont),
        Node::Alt(branches) => {
            for branch in branches {
                if let Some(result) = reference(branch, input, pos, caps.clone(), &mut *cont) {
                    return Some(result);
                }
            }
            None
        }
        Node::Repeat(body, Repeat::Optional) => match reference(body, input, pos, caps.clone(), &mut *cont) {
            Some(result) => Some(result),
            None => cont(pos, caps),
        },
        Node::Repeat(body, Repeat::ZeroOrMore) => reference_greedy(body, input, pos, caps, cont),
        Node::Repeat(body, Repeat::OneOrMore) => {
            reference(body, input, pos, caps, &mut |next, caps| {
                reference_greedy(body, input, next, caps, &mut *cont)
            })
        }
        Node::Group(body, None) => reference(body, input, pos, caps, cont),
        Node::Group(body, Some(index)) => {
            reference(body, input, pos, caps, &mut |next, mut caps| {
                caps[*index] = Some((pos, next));
                cont(next, caps)
            })
        }
    }
}

fn reference_concat(
    items: &[Node],
    input: &[u8],
    pos: usize,
    caps: Vec<Capture>,
    cont: Continuation,
) -> Option<Vec<Capture>> {
    match items.split_first() {
        Some((first, rest)) => reference(first, input, pos, caps, &mut |next, caps| {
            reference_concat(rest, input, next, caps, &mut *cont)
        }),
        None => cont(pos, caps),
    }
}

/// Greedy repetition: one more iteration first, the continuation only after.
fn reference_greedy(
    body: &Node,
    input: &[u8],
    pos: usize,
    caps: Vec<Capture>,
    cont: Continuation,
) -> Option<Vec<Capture>> {
    let deeper = reference(body, input, pos, caps.clone(), &mut |next, caps| {
        if next == pos {
            return None;
        }
        reference_greedy(body, input, next, caps, &mut *cont)
    });
    match deeper {
        Some(result) => Some(result),
        None => cont(pos, caps),
    }
}

/// Leftmost-first match at or after `from`, for the reference.
fn reference_find(
    node: &Node,
    groups: usize,
    input: &[u8],
    from: usize,
) -> Option<(usize, usize, Vec<Capture>)> {
    for start in from..=input.len() {
        let caps = vec![None; groups + 1];
        let mut end = 0;
        let result = reference(node, input, start, caps, &mut |pos, mut caps| {
            end = pos;
            caps[0] = Some((start, pos));
            Some(caps)
        });
        if let Some(caps) = result {
            return Some((start, end, caps));
        }
    }
    None
}

fn reference_replace(
    node: &Node,
    groups: usize,
    input: &[u8],
    template: &template::Template,
    limit: u64,
) -> Vec<u8> {
    let unlimited = limit == 0;
    let mut out = Vec::new();
    let mut count = 0u64;
    let mut search = 0usize;
    let mut out_pos = 0usize;
    let mut last_end: Option<usize> = None;
    loop {
        if !unlimited && count >= limit {
            break;
        }
        if search > input.len() {
            break;
        }
        let (start, end, caps) = match reference_find(node, groups, input, search) {
            Some(found) => found,
            None => break,
        };
        if start == end && last_end == Some(start) {
            if start >= input.len() {
                break;
            }
            search = start + 1;
            continue;
        }
        out.extend_from_slice(&input[out_pos..start]);
        for part in template.parts() {
            match part {
                template::Part::Text(bytes) => out.extend_from_slice(bytes),
                template::Part::Group(group) => {
                    if let Some((start, end)) = caps[*group] {
                        out.extend_from_slice(&input[start..end]);
                    }
                }
            }
        }
        count += 1;
        out_pos = end;
        last_end = Some(end);
        search = if start == end {
            if end >= input.len() {
                input.len() + 1
            } else {
                end + 1
            }
        } else {
            end
        };
    }
    out.extend_from_slice(&input[out_pos..]);
    out
}

fn inputs() -> Vec<Vec<u8>> {
    let mut all = vec![Vec::new()];
    let mut level = vec![Vec::new()];
    for _ in 0..4 {
        let mut next = Vec::new();
        for prefix in &level {
            for byte in *b"ab" {
                let mut candidate = prefix.clone();
                candidate.push(byte);
                next.push(candidate);
            }
        }
        all.extend(next.iter().cloned());
        level = next;
    }
    all
}

fn cases() -> Vec<(Node, usize)> {
    vec![
        (bytes("a"), 0),
        (concat(vec![bytes("a"), bytes("b")]), 0),
        (alt(vec![bytes("a"), bytes("ab")]), 0),
        (concat(vec![alt(vec![bytes("ab"), bytes("a")]), bytes("b")]), 0),
        (concat(vec![group(1, Node::Repeat(Box::new(bytes("a")), Repeat::OneOrMore)), bytes("a")]), 1),
        (
            group(
                1,
                Node::Repeat(
                    Box::new(concat(vec![
                        group(2, Node::Repeat(Box::new(bytes("a")), Repeat::Optional)),
                        bytes("b"),
                    ])),
                    Repeat::OneOrMore,
                ),
            ),
            2,
        ),
        (Node::Repeat(Box::new(bytes("a")), Repeat::ZeroOrMore), 0),
        (Node::Repeat(Box::new(alt(vec![bytes("a"), bytes("b")])), Repeat::ZeroOrMore), 0),
        (
            concat(vec![
                Node::AssertStart,
                Node::Repeat(Box::new(bytes("a")), Repeat::ZeroOrMore),
                Node::AssertEnd,
            ]),
            0,
        ),
        (concat(vec![Node::Repeat(Box::new(bytes("a")), Repeat::Optional), bytes("b")]), 0),
        (alt(vec![bytes(""), bytes("a")]), 0),
        (
            concat(vec![
                Node::Repeat(Box::new(bytes("aa")), Repeat::OneOrMore),
                Node::Repeat(Box::new(bytes("b")), Repeat::Optional),
            ]),
            0,
        ),
        (group(1, alt(vec![concat(vec![bytes("a"), bytes("b")]), bytes("a")])), 1),
        (Node::Repeat(Box::new(group(1, alt(vec![bytes("a"), bytes("b")]))), Repeat::OneOrMore), 1),
        (concat(vec![Node::AssertStart, bytes("a")]), 0),
        (
            concat(vec![
                group(1, Node::Repeat(Box::new(Node::Class(vec![(b'a', b'b')])), Repeat::OneOrMore)),
                Node::AssertEnd,
            ]),
            1,
        ),
    ]
}

#[test]
fn vm_agrees_with_the_reference_matcher() {
    let mut vm = Vm::new();
    for (node, groups) in cases() {
        let ast = parse::Ast {
            node: node.clone(),
            groups,
            names: BTreeMap::new(),
        };
        let program = compile::compile(&ast, DOTALL, MULTILINE).expect("program compiles");
        for input in inputs() {
            vm.reset(limits::MAX_DISPATCHES);
            let actual = vm.find(&program, &input, 0).expect("budget").map(|found| {
                let mut caps = Vec::new();
                for group in 0..=groups {
                    let start = found.caps.slots[2 * group];
                    let end = found.caps.slots[2 * group + 1];
                    caps.push(if start != vm::UNSET && end != vm::UNSET {
                        Some((start as usize, end as usize))
                    } else {
                        None
                    });
                }
                (found.start, found.end, caps)
            });
            let expected = reference_find(&node, groups, &input, 0);
            assert_eq!(actual, expected, "pattern {node:?} input {input:?}");
        }
    }
}

#[test]
fn replacement_agrees_with_the_reference() {
    let mut vm_holder: Option<Vm> = None;
    for (node, groups) in cases() {
        let ast = parse::Ast {
            node: node.clone(),
            groups,
            names: BTreeMap::new(),
        };
        let program = compile::compile(&ast, DOTALL, MULTILINE).expect("program compiles");
        let names = BTreeMap::new();
        let template = template::compile(b"<$1>", groups, &names).expect("template");
        let regex = Regex {
            program,
            groups,
            names: names.clone(),
            vm: std::cell::RefCell::new(vm_holder.take().unwrap_or_else(Vm::new)),
        };
        for input in inputs() {
            for limit in [0u64, 1, 2] {
                let mut out = Vec::new();
                regex
                    .replace_into(&mut out, &input, &template, limit)
                    .expect("fits");
                let expected = reference_replace(&node, groups, &input, &template, limit);
                assert_eq!(out, expected, "pattern {node:?} input {input:?} limit {limit}");
            }
        }
        vm_holder = Some(regex.vm.into_inner());
    }
}

// ---------------------------------------------------------------------------
// Structural invariants
// ---------------------------------------------------------------------------

#[test]
fn compiled_programs_are_validated_and_bounded() {
    let regex = compile_regex("(a|ab)+(?:c)?[a-z]$");
    assert!(regex.program.insts.len() <= limits::MAX_INSTRS);
    assert_eq!(regex.program.slots, 2 * (regex.groups() + 1));
    for inst in &regex.program.insts {
        match *inst {
            Inst::Split(first, second) => {
                assert!((first as usize) < regex.program.insts.len());
                assert!((second as usize) < regex.program.insts.len());
            }
            Inst::Jmp(target) => assert!((target as usize) < regex.program.insts.len()),
            Inst::Save(slot) => assert!((slot as usize) < regex.program.slots),
            Inst::Class(class) => assert!((class as usize) < regex.program.classes.len()),
            Inst::Byte(_) | Inst::Dot | Inst::AssertStart | Inst::AssertEnd | Inst::Match => {}
        }
    }
    // A start prefilter is only present when no empty match or anchor can start.
    assert!(regex.program.start_bytes.is_some());
    assert!(compile_regex("a*").program.start_bytes.is_none());
    assert!(compile_regex("^a").program.start_bytes.is_none());
}
