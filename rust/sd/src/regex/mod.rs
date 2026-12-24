//! Bounded regular-expression replacement.
//!
//! This module is pure: every function maps bytes to bytes. It owns the language
//! parser, the bytecode compiler, the ordered Thompson VM and the replacement
//! template, and it enforces every cap this build promises.
//!
//! Guarantees of a compiled [`Regex`]:
//!
//! * a match is the leftmost one, and among matches that start at the same byte
//!   the first alternative in the pattern wins;
//! * `?`, `*` and `+` are greedy and only carry nonnullable bodies, so the VM
//!   cannot loop on the same position;
//! * captures are path local: a repeated group keeps the last iteration that
//!   participated, and group 0 spans the whole match;
//! * `.` consumes exactly one valid UTF-8 scalar and refuses malformed bytes;
//! * anchors look at the unit the VM was handed, with `^`/`$` line aware when
//!   multiline is on;
//! * the work is bounded: at most 512 instructions, 512 threads, a closure
//!   worklist no larger than the program, and a dispatch budget per unit.

pub mod compile;
pub mod limits;
pub mod parse;
pub mod template;
pub mod vm;

use std::cell::RefCell;
use std::collections::BTreeMap;

use compile::Program;
use template::Part;
use vm::Vm;

pub use limits::{MAX_AGGREGATE, MAX_UNIT};
pub use template::Template;

/// Message reported when a pattern is larger than [`limits::MAX_PATTERN`].
pub const REASON_PATTERN: &str = "this build of sd runs patterns up to 4 KiB";
/// Message reported when a unit is larger than [`limits::MAX_UNIT`].
pub const UNIT_LIMIT: &str = "this build of sd runs a regular expression over at most 8 MiB of input at a time; pass -p to preview, or split the input";
/// Message reported when an across-mode read is larger than
/// [`limits::MAX_AGGREGATE`].
pub const AGGREGATE_LIMIT: &str =
    "this build of sd runs a regular expression over at most 64 MiB of input in one run";
/// Message reported when one unit's output would be larger than
/// [`limits::MAX_OUTPUT`].
pub const OUTPUT_LIMIT: &str =
    "this build of sd writes at most 64 MiB for one unit of a regular expression";
/// Message reported when one unit needs more than [`limits::MAX_DISPATCHES`].
pub const FUEL_LIMIT: &str =
    "this build of sd spends at most 64000000 instructions on one unit of a regular expression";

/// Matching options this build's flags select.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// `s`: `.` also matches LF.
    pub dotall: bool,
    /// Multiline, on unless `e` or a lone `s` turns it off.
    pub multiline: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            dotall: false,
            multiline: true,
        }
    }
}

/// Reads the flag bytes of `-f/--flags`.
///
/// `c` is case sensitive matching, which is the only mode this build has; `e`
/// disables multiline and always wins; `s` enables dotall and disables multiline
/// unless `m` occurs anywhere; `m` otherwise has no effect. A repeat inside one
/// value is allowed.
pub fn parse_flags(flags: &[u8]) -> Result<Options, Vec<u8>> {
    for (index, byte) in flags.iter().enumerate() {
        match byte {
            b'c' | b'e' | b'm' | b's' => {}
            _ => {
                let value = String::from_utf8_lossy(flags);
                return Err(format!(
                    "error: invalid regex flags `{value}`: this build of sd runs `c`, `e`, `m` and `s` only, and byte {index} is not one of them\n"
                )
                .into_bytes());
            }
        }
    }
    let dotall = flags.contains(&b's');
    let multiline = if flags.contains(&b'e') {
        false
    } else if flags.contains(&b'm') {
        true
    } else {
        !dotall
    };
    Ok(Options { dotall, multiline })
}

/// A compiled pattern.
pub struct Regex {
    program: Program,
    groups: usize,
    names: BTreeMap<String, usize>,
    vm: RefCell<Vm>,
}

impl Regex {
    /// Compiles `pattern`, or returns the rendered diagnostic.
    ///
    /// Every refusal carries a position: a cap on the pattern, the syntax, the
    /// nesting or the captures points at the byte that produced it, and the
    /// instruction cap points one byte past the last pattern byte.
    pub fn compile(pattern: &[u8], options: Options) -> Result<Regex, Vec<u8>> {
        if pattern.len() > limits::MAX_PATTERN {
            return Err(render(pattern, REASON_PATTERN, (0, 1)));
        }
        let ast =
            parse::parse(pattern).map_err(|error| render(pattern, &error.reason, error.span))?;
        let program = compile::compile(&ast, options.dotall, options.multiline).map_err(|error| {
            match error {
                compile::CompileError::Instructions => {
                    render(pattern, compile::REASON_INSTRS, (pattern.len(), pattern.len() + 1))
                }
                compile::CompileError::Internal(reason) => render_plain(&reason),
            }
        })?;
        Ok(Regex {
            program,
            groups: ast.groups,
            names: ast.names,
            vm: RefCell::new(Vm::new()),
        })
    }

    /// Number of capturing groups, excluding group 0.
    pub fn groups(&self) -> usize {
        self.groups
    }

    /// Compiles a replacement template against this pattern's groups.
    pub fn template(&self, raw: &[u8]) -> Result<Template, Vec<u8>> {
        template::compile(raw, self.groups(), &self.names)
    }

    /// Appends the result of replacing matches in `input` onto `out`.
    ///
    /// The returned count is the number of replacements. A limit of `0` means
    /// unlimited. `Err` carries a limit message without any prefix.
    pub fn replace_into(
        &self,
        out: &mut Vec<u8>,
        input: &[u8],
        template: &Template,
        limit: u64,
    ) -> Result<u64, Vec<u8>> {
        self.replace_into_with_fuel(out, input, template, limit, limits::MAX_DISPATCHES)
    }

    /// [`Regex::replace_into`] with an explicit dispatch budget.
    pub fn replace_into_with_fuel(
        &self,
        out: &mut Vec<u8>,
        input: &[u8],
        template: &Template,
        limit: u64,
        fuel: u64,
    ) -> Result<u64, Vec<u8>> {
        if input.len() > limits::MAX_UNIT {
            return Err(UNIT_LIMIT.as_bytes().to_vec());
        }
        let mut vm = self.vm.borrow_mut();
        vm.reset(fuel);
        let unlimited = limit == 0;
        let mut count = 0u64;
        // `search` is where the next match may start, `out_pos` is where the
        // yet uncopied input begins. They differ after an empty match.
        let mut search = 0usize;
        let mut out_pos = 0usize;
        let mut last_end: Option<usize> = None;
        let length = input.len();
        loop {
            if !unlimited && count >= limit {
                break;
            }
            if search > length {
                break;
            }
            let found = match vm.find(&self.program, input, search) {
                Ok(Some(found)) => found,
                Ok(None) => break,
                Err(()) => return Err(FUEL_LIMIT.as_bytes().to_vec()),
            };
            // An empty match exactly where the previous match ended would
            // duplicate that match; the scan moves one byte on instead.
            if found.start == found.end && last_end == Some(found.start) {
                if found.start >= length {
                    break;
                }
                search = found.start + 1;
                continue;
            }
            append(out, &input[out_pos..found.start])?;
            for part in template.parts() {
                match part {
                    Part::Text(bytes) => append(out, bytes)?,
                    Part::Group(group) => {
                        let start = found.caps.slots[2 * group];
                        let end = found.caps.slots[2 * group + 1];
                        if start != vm::UNSET && end != vm::UNSET && start <= end {
                            append(out, &input[start as usize..end as usize])?;
                        }
                    }
                }
            }
            count += 1;
            out_pos = found.end;
            last_end = Some(found.end);
            search = if found.start == found.end {
                if found.end >= length {
                    length + 1
                } else {
                    found.end + 1
                }
            } else {
                found.end
            };
        }
        append(out, &input[out_pos..])?;
        Ok(count)
    }
}

fn append(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), Vec<u8>> {
    if out.len().saturating_add(bytes.len()) > limits::MAX_OUTPUT {
        return Err(OUTPUT_LIMIT.as_bytes().to_vec());
    }
    out.extend_from_slice(bytes);
    Ok(())
}

/// Renders a pattern refusal in the oracle's shape: the original pattern, a
/// caret at `span` and the reason.
fn render(pattern: &[u8], reason: &str, (start, end): (usize, usize)) -> Vec<u8> {
    let mut message = b"error: invalid regex regex parse error:\n    ".to_vec();
    message.extend_from_slice(pattern);
    message.extend_from_slice(b"\n    ");
    message.extend(std::iter::repeat_n(b' ', start));
    message.extend(std::iter::repeat_n(b'^', end.max(start + 1) - start));
    message.push(b'\n');
    message.extend_from_slice(b"error: ");
    message.extend_from_slice(reason.as_bytes());
    message.push(b'\n');
    message
}

/// Renders a refusal that has no single byte to point at.
fn render_plain(reason: &str) -> Vec<u8> {
    format!("error: {reason}\n").into_bytes()
}

#[cfg(test)]
mod tests;
