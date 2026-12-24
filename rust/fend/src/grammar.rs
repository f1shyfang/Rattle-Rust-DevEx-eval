//! Bounded ASCII expression grammar, compiled to a postfix program.
//!
//! The grammar is the historical architect's, with the quantity layer of this
//! stage filled in:
//!
//! ```text
//! expression     := conversion
//! conversion     := additive (connector target)*
//! connector      := "to" | "as" | in      // `in` only in conversion position
//! target         := additive | "fraction"
//! additive       := multiplicative (("+" | "-") multiplicative)*
//! multiplicative := unary (("*" | "/") unary | unit_suffix)*
//! unary          := ("+" | "-") unary | power
//! power          := primary (("^" | "**") unary)?
//! primary        := number | name | "(" expression ")"
//! unit_suffix    := name ("^" ["+" | "-"] integer)?
//! ```
//!
//! `unary` taking a `power` as its operand is what makes `-2^2` equal `-4`
//! while `(-2)^2` is `4`, and `power` taking a `unary` on its right is what
//! makes `2^-3` equal `0.125` and keeps `^` right-associative (`2^3^2` is
//! `2^9`). A `name` is a unit factor, `1` of an admitted unit, and a bare
//! integer exponent written directly after it powers that factor, so `3 m^2` is
//! `3 * (m^2)` and never `(3 m)^2`. A parenthesised or fractional exponent is
//! not a unit exponent, so it reaches the unit factor through the ordinary power
//! operator instead, which makes `3 m^(2)` equal `3 m^2` exactly like `3 m^2`.
//! Squaring the whole term is what a group is for: `(3 m)^2` is `9 m^2`.
//! Implicit multiplication other than a unit suffix, such as `2(3)`, is out of
//! scope and is a syntax error.
//!
//! A scalar power is the rational core's, so `x^0` is `1` for every nonzero `x`
//! while `0^0` is [`GrammarError::Arithmetic`] wrapping
//! [`RationalError::ZeroToThePowerOfZero`], reported as "zero to the power of
//! zero is undefined", which is what the comparator and the pinned reference
//! say. Zero keeps its positive powers (`0^2` is `0`) and `0^-n` stays a division
//! by zero. A unit suffix is unaffected, because it powers the unit factor whose
//! coefficient is one, so `1 m^0` is still the plain number `1`.
//!
//! Names resolve to the admitted units of [`crate::unit`]; a name outside that
//! table is [`GrammarError::UnknownUnit`], so `mile`, `Km` and `pi` are rejected
//! rather than guessed at. A name after an operand is a `unit_suffix`, the
//! implicit multiplication of that unit factor at the multiplicative level, so
//! the suffix applies after a pending scalar power and then chains
//! left-associatively with the products and quotients around it: `1/3 kg` is one
//! third of a kilogram, `2/3kg` two thirds, `8/2 m^2` is `4 m^2`, `2^-3 m` is
//! `0.125 m`, and `1 m/s` is one metre per second. An explicit group still
//! decides, so `1/(3kg)` carries `kg^-1`. The same rule makes `1m/1s` the
//! chained product `1 m s` -- `1 m` divided by `1`, then multiplied by `s` --
//! while `1m/(1s)` is `1 m / s`.
//!
//! Conversion is the loosest level and is resolved before anything else is
//! compiled: the tokens left of the connector are one expression, the tokens
//! right of it are the next region, and each connector contributes one
//! conversion, so a chain applies left to right. `1 m to cm to mm` is
//! `((1 m to cm) to mm)` and is `1000 mm`, because the first conversion is
//! evaluated, then the second. `to` and `as` are always connectors. `in` is
//! contextual, because it is also the inch, and three readings compete for it:
//! a converter after a quantity that already carries a unit is the strongest, so
//! `1 m in cm` and `1 m in in` both convert; a lone trailing `in` after an
//! existing unit, which has no target to introduce, is next, so `1 m in` and
//! `1 in in` are incomplete conversions rather than products; and a converter
//! after a bare number is last, which is the only reading `1 in cm` has left.
//! `1 in` is one inch because a trailing `in` needs a unit name before it, and
//! `1 in in cm` converts an inch to centimetres because the earlier `in` stays the
//! unit. Accepting `in` as a unit symbol as well as a connector is a deliberate
//! choice of this candidate; a reference that refuses the symbol only ever
//! exercises the connector reading.
//!
//! A region that is exactly `fraction` is not a conversion target but the
//! reduced-fraction selector for the whole result, and it may sit anywhere in the
//! chain: `1 ft to m to fraction` is `381/1250 m`, and `1/3 m to fraction to cm`
//! converts first and renders `100/3 cm`. `to fraction`, `as fraction` and
//! `in fraction` all select the same rendering, and the value it renders is the
//! one the expression already had, because the coefficient is neither rounded,
//! rescaled nor converted and the display unit is kept: `1/3 kg to fraction` is
//! `1/3 kg` where the same input without the selector is `approx. 0.3333333333
//! kg`. Only the bare name is a selector, because `fraction` is not an admitted
//! unit, so a factor spelled `fraction` in a product, a quotient or a power is
//! [`GrammarError::UnknownUnit`] like any other unknown name.
//!
//! A conversion target is compiled like any other expression, with two rules of
//! its own. An explicit unit power past the exponent cap is a syntax error there,
//! since it is a limit of the written form rather than a measured overflow, so
//! `1 m to m^33` is "unexpected input found" while a source `1 m^33` reaches
//! [`GrammarError::ExponentOutOfRange`]. And every factor the target names is kept
//! for the display, in written order, with its written exponent (zero included),
//! its repeats and its spelling, so `1 m to cm^0*m` is `1 cm^0 m`, `1 m^2 to
//! cm*cm` is `10000 cm cm` and `1 s to m*m` names `m m`. That is display state
//! beside the calculation: the unit and the dimension a target folds into are the
//! canonical ones, which is why the same failure quotes `meter^2` after `m m`.
//! A target that is not a product or quotient of factors -- an addition, or a
//! power of a group -- names no ordered factor list, and displays the canonical
//! unit instead.
//!
//! Parsing is iterative. [`tokenize`] bounds the input at [`MAX_INPUT_BYTES`]
//! (16 KiB) and [`MAX_TOKENS`] (1024), [`to_postfix`] runs a shunting-yard loop
//! bounded by [`MAX_NESTING_DEPTH`] (64) parentheses levels, and
//! [`eval_program`] walks the resulting flat program with an explicit value
//! stack. Neither long prefix chains (`-----1`) nor long power chains
//! (`1^1^1^...`) recurse at all, so their cost is bounded by the token budget
//! rather than by parenthesis depth, and no input can turn chain length into
//! call-stack depth.
//!
//! Operator recognition is longest-match: `**` is a single power token, so
//! `2**3` is `8`, while `2***3` reads as `**` followed by `*` and is a syntax
//! error, because a binary operator cannot stand where an operand is required.

use crate::format::FormatMode;
use crate::quantity::{format_quantity_with, Quantity, QuantityError};
use crate::rational::{ParseError, Rational, RationalError, MAX_POW_EXPONENT};
use crate::unit::{UnitId, Written, WrittenFactor};

/// Largest accepted input, in bytes: 16 KiB.
pub const MAX_INPUT_BYTES: usize = 16 * 1024;

/// Largest accepted token count, including parentheses.
pub const MAX_TOKENS: usize = 1024;

/// Deepest accepted parenthesis nesting.
pub const MAX_NESTING_DEPTH: usize = 64;

/// The name a conversion target may carry instead of a unit: the selector for
/// the reduced-fraction rendering.
const FRACTION_SELECTOR: &str = "fraction";

/// Largest accepted absolute power exponent, as an `i128` for comparison.
///
/// This is the rational core's [`MAX_POW_EXPONENT`], so the grammar cap and the
/// arithmetic cap cannot drift apart.
pub const MAX_POWER_EXPONENT: i128 = MAX_POW_EXPONENT as i128;

/// A half-open byte range `[start, end)` into the input.
///
/// The grammar is ASCII-only, so byte offsets and character offsets coincide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    /// Offset of the first byte.
    pub start: usize,
    /// Offset one past the last byte.
    pub end: usize,
}

impl Span {
    /// Build a span from its bounds.
    pub const fn new(start: usize, end: usize) -> Self {
        Span { start, end }
    }

    /// Number of bytes covered.
    pub const fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// Whether the span covers no bytes.
    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }

    /// The covered slice of `input`, or `""` when the span does not fit.
    pub fn text(self, input: &str) -> &str {
        input.get(self.start..self.end).unwrap_or("")
    }
}

/// The kind of a lexical token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    /// A numeric literal, already parsed into its exact value.
    Number(Rational),
    /// A name: an admitted unit, or a `to`/`as`/`in` conversion keyword.
    Ident,
    /// Binary addition or unary plus.
    Plus,
    /// Binary subtraction or unary minus.
    Minus,
    /// Multiplication.
    Star,
    /// Division.
    Slash,
    /// Power; both `^` and `**` produce this kind.
    Caret,
    /// `(`.
    LParen,
    /// `)`.
    RParen,
}

/// A token and the byte range it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    /// What the token is.
    pub kind: TokenKind,
    /// Where it is.
    pub span: Span,
}

/// One instruction of a postfix program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstrKind {
    /// Push a literal value.
    Push(Rational),
    /// Push `1` of an admitted unit: the factor a unit name stands for.
    PushUnit(UnitId),
    /// Negate the top value.
    Neg,
    /// Add the top two values.
    Add,
    /// Subtract the second value from the top one.
    Sub,
    /// Multiply the top two values.
    Mul,
    /// Divide the second value by the top one.
    Div,
    /// Raise the second value to the top one, which must be a signed integer.
    Pow,
    /// Convert the second value to the unit of the top one, whose written form
    /// is kept as the display of the result.
    Convert {
        /// The factors the target was written with, in written order, for the
        /// display and for the units a failure names.
        written: Written,
    },
}

/// A postfix instruction and the byte range of the operator or literal it came
/// from, so evaluation errors can point at the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instr {
    /// What to do.
    pub kind: InstrKind,
    /// Where it is.
    pub span: Span,
}

/// Errors produced by lexing, parsing and evaluating an expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrammarError {
    /// The input held no tokens at all.
    EmptyExpression,
    /// The input is longer than [`MAX_INPUT_BYTES`].
    InputTooLong {
        /// Actual length in bytes.
        bytes: usize,
        /// The limit that was exceeded.
        limit: usize,
    },
    /// The input produced more than [`MAX_TOKENS`] tokens.
    TooManyTokens {
        /// The limit that was exceeded.
        limit: usize,
    },
    /// Parentheses nested deeper than [`MAX_NESTING_DEPTH`].
    NestingTooDeep {
        /// The limit that was exceeded.
        limit: usize,
    },
    /// A non-ASCII byte appeared in the input.
    NonAsciiInput {
        /// Offset of the offending byte.
        at: usize,
    },
    /// A byte that starts no token appeared in the input.
    UnexpectedCharacter {
        /// Offset of the offending byte.
        at: usize,
        /// The byte, as a character.
        character: char,
    },
    /// A numeric literal was well formed as a token but is not representable.
    InvalidNumber {
        /// The literal's byte range.
        span: Span,
        /// Why it was rejected.
        error: ParseError,
    },
    /// A token appeared where the grammar required something else.
    UnexpectedToken {
        /// The token's byte range.
        span: Span,
        /// What the grammar required there.
        expected: &'static str,
    },
    /// The input ended where the grammar required more.
    UnexpectedEnd {
        /// What the grammar required at the end.
        expected: &'static str,
    },
    /// A `)` had no matching `(`, or followed no operand.
    UnexpectedCloseParenthesis {
        /// The `)` byte range.
        span: Span,
    },
    /// A `(` was never closed.
    UnclosedParenthesis {
        /// The `(` byte range.
        span: Span,
    },
    /// A name is not one of the admitted units.
    UnknownUnit {
        /// The name's byte range.
        span: Span,
    },
    /// An operation needs identical units and the operands do not have them.
    IncompatibleUnits {
        /// The operator's byte range.
        span: Span,
    },
    /// A unit exponent went past the supported magnitude.
    UnitExponentOutOfRange {
        /// The unit name's or the operator's byte range.
        span: Span,
    },
    /// A power exponent carried a unit.
    ExponentWithUnit {
        /// The exponent operator's byte range.
        span: Span,
    },
    /// A power exponent was not a whole number.
    NonIntegerExponent {
        /// The exponent operator's byte range.
        span: Span,
        /// The exponent that was supplied.
        exponent: Rational,
    },
    /// A power exponent was a whole number outside the supported magnitude.
    ExponentOutOfRange {
        /// The exponent operator's byte range.
        span: Span,
        /// The exponent that was supplied.
        exponent: i128,
    },
    /// Exact arithmetic failed while evaluating an operator.
    Arithmetic {
        /// The operator's byte range.
        span: Span,
        /// Why the operation failed.
        error: RationalError,
    },
    /// A hand-built program was not a well-formed postfix sequence.
    MalformedProgram {
        /// The instruction's byte range.
        span: Span,
    },
}

impl core::fmt::Display for GrammarError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            GrammarError::EmptyExpression => f.write_str("the expression is empty"),
            GrammarError::InputTooLong { bytes, limit } => write!(
                f,
                "the input is {bytes} bytes, more than the {limit}-byte limit"
            ),
            GrammarError::TooManyTokens { limit } => {
                write!(f, "the expression needs more than {limit} tokens")
            }
            GrammarError::NestingTooDeep { limit } => {
                write!(f, "parentheses nest deeper than {limit} levels")
            }
            GrammarError::NonAsciiInput { at } => write!(f, "non-ASCII byte at offset {at}"),
            GrammarError::UnexpectedCharacter { at, character } => {
                write!(f, "unexpected character {character:?} at offset {at}")
            }
            GrammarError::InvalidNumber { span, error } => write!(
                f,
                "invalid number at bytes {}..{}: {error}",
                span.start, span.end
            ),
            GrammarError::UnexpectedToken { span, expected } => write!(
                f,
                "expected {expected} at bytes {}..{}",
                span.start, span.end
            ),
            GrammarError::UnexpectedEnd { expected } => {
                write!(f, "the expression ends where {expected} was required")
            }
            GrammarError::UnexpectedCloseParenthesis { span } => {
                write!(f, "unmatched ')' at offset {}", span.start)
            }
            GrammarError::UnclosedParenthesis { span } => {
                write!(f, "unclosed '(' at offset {}", span.start)
            }
            GrammarError::UnknownUnit { span } => write!(
                f,
                "the name at bytes {}..{} is not an admitted unit",
                span.start, span.end
            ),
            GrammarError::IncompatibleUnits { span } => {
                write!(f, "the units are not compatible at offset {}", span.start)
            }
            GrammarError::UnitExponentOutOfRange { span } => write!(
                f,
                "a unit exponent at offset {} is outside the supported magnitude",
                span.start
            ),
            GrammarError::ExponentWithUnit { span } => {
                write!(f, "the exponent at offset {} carries a unit", span.start)
            }
            GrammarError::NonIntegerExponent { span, exponent } => write!(
                f,
                "the exponent at offset {} is {exponent}, which is not a whole number",
                span.start
            ),
            GrammarError::ExponentOutOfRange { span, exponent } => write!(
                f,
                "the exponent {exponent} at offset {} is outside the supported \
                 magnitude {MAX_POWER_EXPONENT}",
                span.start
            ),
            GrammarError::Arithmetic { span, error } => {
                write!(f, "{error} at offset {}", span.start)
            }
            GrammarError::MalformedProgram { span } => {
                write!(f, "malformed postfix program at offset {}", span.start)
            }
        }
    }
}

impl std::error::Error for GrammarError {}

/// A failed evaluation that keeps the operands of an incompatible operation.
///
/// [`eval_program`] reports this as a [`GrammarError`], which carries byte spans
/// and no quantities. A caller that has to name the units -- the command-line
/// interface mirrors the reference diagnostic, "cannot convert from m to s:
/// units 'meter' and 'second' are incompatible" -- evaluates through
/// [`eval_program_detailed`] instead, which keeps them, display included, in
/// [`EvalFailure::IncompatibleUnits`].
///
/// The operands are boxed because two whole quantities would make every `Result`
/// in this module large, and a failure is a value nothing measures the size of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvalFailure {
    /// A failure [`GrammarError`] already describes.
    Grammar(GrammarError),
    /// `+`, `-` or a conversion needed identical units and the operands do not
    /// have them.
    ///
    /// `source` is the operand that would have to change: the right operand of
    /// `+`/`-`, or the expression being converted. `target` is what it would
    /// have to change into: the left operand, or the conversion target. Both are
    /// whole quantities, so a target that was written as `h/h` is named `h / h`
    /// and not by the canonical unit its factors fold into.
    IncompatibleUnits {
        /// The operator's or connector's byte range.
        span: Span,
        /// The operand that would have to be converted.
        source: Box<Quantity>,
        /// What it would have to be converted into.
        target: Box<Quantity>,
    },
}

impl From<GrammarError> for EvalFailure {
    fn from(error: GrammarError) -> Self {
        EvalFailure::Grammar(error)
    }
}

impl EvalFailure {
    /// The same failure as the core's own error type, dropping operand units.
    pub fn into_grammar_error(self) -> GrammarError {
        match self {
            EvalFailure::Grammar(error) => error,
            EvalFailure::IncompatibleUnits { span, .. } => GrammarError::IncompatibleUnits { span },
        }
    }
}

/// Split `input` into tokens carrying byte spans.
///
/// Space, tab, line feed, vertical tab, form feed and carriage return separate
/// tokens and are part of no span; every other byte starts one, and a non-ASCII
/// byte is [`GrammarError::NonAsciiInput`]. The byte budget is checked before
/// any lexing, then every token counts against [`MAX_TOKENS`], so an over-long
/// input reports [`GrammarError::InputTooLong`] even when it would also be over
/// the token budget.
pub fn tokenize(input: &str) -> Result<Vec<Token>, GrammarError> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(GrammarError::InputTooLong {
            bytes: input.len(),
            limit: MAX_INPUT_BYTES,
        });
    }
    let bytes = input.as_bytes();
    let mut tokens: Vec<Token> = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        // `is_ascii_whitespace` is space, tab, line feed, form feed and carriage
        // return; the vertical tab is admitted here as well, which is the set the
        // historical lexer accepts.
        if byte.is_ascii_whitespace() || byte == b'\x0b' {
            index += 1;
            continue;
        }
        if !byte.is_ascii() {
            return Err(GrammarError::NonAsciiInput { at: index });
        }
        let start = index;
        let kind = match byte {
            b'+' => {
                index += 1;
                TokenKind::Plus
            }
            b'-' => {
                index += 1;
                TokenKind::Minus
            }
            b'*' => {
                // Longest match: `**` is a single power token.
                if bytes.get(index + 1) == Some(&b'*') {
                    index += 2;
                    TokenKind::Caret
                } else {
                    index += 1;
                    TokenKind::Star
                }
            }
            b'/' => {
                index += 1;
                TokenKind::Slash
            }
            b'^' => {
                index += 1;
                TokenKind::Caret
            }
            b'(' => {
                index += 1;
                TokenKind::LParen
            }
            b')' => {
                index += 1;
                TokenKind::RParen
            }
            b'0'..=b'9' => lex_number(input, &mut index)?,
            b'.' if bytes.get(index + 1).is_some_and(u8::is_ascii_digit) => {
                lex_number(input, &mut index)?
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                index += 1;
                while bytes
                    .get(index)
                    .is_some_and(|next| next.is_ascii_alphanumeric() || *next == b'_')
                {
                    index += 1;
                }
                TokenKind::Ident
            }
            other => {
                return Err(GrammarError::UnexpectedCharacter {
                    at: index,
                    character: other as char,
                })
            }
        };
        if tokens.len() >= MAX_TOKENS {
            return Err(GrammarError::TooManyTokens { limit: MAX_TOKENS });
        }
        tokens.push(Token {
            kind,
            span: Span::new(start, index),
        });
    }
    Ok(tokens)
}

/// Lex a decimal literal starting at `*index`, advancing past it.
///
/// The literal is the stage-one rational form without a leading sign: digits
/// with a complete fraction and a complete scientific exponent. A sign is always
/// a grammar operator, so `-3` is unary minus applied to `3` and its scope stays
/// visible to the parser. Completeness is checked here, on the written form: a
/// point must be followed by a digit, so `3.` and `1.e3` are rejected rather
/// than completed, and an `e`/`E` after the mantissa must introduce an exponent,
/// so `1e` and `1e+` are rejected instead of being read as a number and a name.
/// Both are reported as numbers that stop inside their own syntax, which is
/// `ParseError::MissingDigits` and `ParseError::MalformedExponent`.
fn lex_number(input: &str, index: &mut usize) -> Result<TokenKind, GrammarError> {
    let bytes = input.as_bytes();
    let start = *index;
    while bytes.get(*index).is_some_and(u8::is_ascii_digit) {
        *index += 1;
    }
    if bytes.get(*index) == Some(&b'.') {
        *index += 1;
        if !bytes.get(*index).is_some_and(u8::is_ascii_digit) {
            return Err(GrammarError::InvalidNumber {
                span: Span::new(start, *index),
                error: ParseError::MissingDigits,
            });
        }
        while bytes.get(*index).is_some_and(u8::is_ascii_digit) {
            *index += 1;
        }
    }
    if matches!(bytes.get(*index).copied(), Some(b'e' | b'E')) {
        *index += 1;
        if matches!(bytes.get(*index).copied(), Some(b'+' | b'-')) {
            *index += 1;
        }
        if !bytes.get(*index).is_some_and(u8::is_ascii_digit) {
            return Err(GrammarError::InvalidNumber {
                span: Span::new(start, *index),
                error: ParseError::MalformedExponent,
            });
        }
        while bytes.get(*index).is_some_and(u8::is_ascii_digit) {
            *index += 1;
        }
    }
    let text = input.get(start..*index).unwrap_or("");
    Rational::parse(text)
        .map(TokenKind::Number)
        .map_err(|error| GrammarError::InvalidNumber {
            span: Span::new(start, *index),
            error,
        })
}

/// An operator waiting on the shunting-yard stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StackOp {
    LParen,
    UnaryPlus,
    UnaryMinus,
    Add,
    Sub,
    Mul,
    Div,
    Pow,
    /// Implicit multiplication by a unit suffix.
    UnitMul,
}

impl StackOp {
    /// Binding strength; larger binds tighter.
    ///
    /// `Pow` is tightest so that `-2^2` is `-(2^2)`, unary signs sit between
    /// powers and multiplication, and the two binary levels keep their usual
    /// order. A unit suffix is the third operator of the multiplicative level:
    /// it binds exactly like `*` and `/`, so a suffix applies after a pending
    /// scalar power and chains left-associatively with the products and
    /// quotients around it.
    const fn binding(self) -> u8 {
        match self {
            StackOp::LParen => 0,
            StackOp::Add | StackOp::Sub => 1,
            StackOp::Mul | StackOp::Div | StackOp::UnitMul => 2,
            StackOp::UnaryPlus | StackOp::UnaryMinus => 3,
            StackOp::Pow => 4,
        }
    }

    /// Whether the operator groups to the right; only `^` does.
    const fn is_right_associative(self) -> bool {
        matches!(self, StackOp::Pow)
    }
}

/// A stack entry: the operator and the span of the token that produced it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pending {
    op: StackOp,
    span: Span,
}

/// Append the postfix instruction for a stack operator.
///
/// Unary plus is the identity and a parenthesis marker is never emitted, so
/// both contribute nothing to the program.
fn emit(program: &mut Vec<Instr>, pending: Pending) {
    let kind = match pending.op {
        StackOp::LParen | StackOp::UnaryPlus => return,
        StackOp::UnaryMinus => InstrKind::Neg,
        StackOp::Add => InstrKind::Add,
        StackOp::Sub => InstrKind::Sub,
        StackOp::Mul => InstrKind::Mul,
        StackOp::Div => InstrKind::Div,
        StackOp::Pow => InstrKind::Pow,
        StackOp::UnitMul => InstrKind::Mul,
    };
    program.push(Instr {
        kind,
        span: pending.span,
    });
}

/// Pop operators that bind at least as tightly as `op`, then push `op`.
fn push_binary(program: &mut Vec<Instr>, stack: &mut Vec<Pending>, op: StackOp, span: Span) {
    let binding = op.binding();
    while let Some(top) = stack.last().copied() {
        let top_binding = top.op.binding();
        let is_marker = matches!(top.op, StackOp::LParen);
        let should_pop = !is_marker
            && if op.is_right_associative() {
                top_binding > binding
            } else {
                top_binding >= binding
            };
        if !should_pop {
            break;
        }
        if let Some(pending) = stack.pop() {
            emit(program, pending);
        }
    }
    stack.push(Pending { op, span });
}

/// Whether a token spells one of the two hard conversion keywords.
///
/// `in` is a keyword as well, but only in conversion position, so the caller
/// decides its reading; see [`find_connector`].
fn is_hard_connector(token: Token, input: &str) -> bool {
    matches!(token.span.text(input), "to" | "as")
}

/// Whether a token spells an admitted unit name.
fn is_unit_name(token: Token, input: &str) -> bool {
    matches!(token.kind, TokenKind::Ident) && UnitId::resolve(token.span.text(input)).is_some()
}

/// Whether a token can end an operand: a number, a `)` or an admitted unit.
fn can_end_operand(token: Token, input: &str) -> bool {
    matches!(token.kind, TokenKind::Number(_) | TokenKind::RParen) || is_unit_name(token, input)
}

/// Whether a token ends a quantity that already carries a unit: a `)` or an
/// admitted unit name.
///
/// A bare number does not count, which is what keeps the inch of `1 in` a unit
/// and keeps `1 in in` an incomplete conversion rather than a conversion of the
/// plain `1`.
fn ends_unit_bearing(token: Token, input: &str) -> bool {
    matches!(token.kind, TokenKind::RParen) || is_unit_name(token, input)
}

/// Whether a token can start an operand: a number, a `(`, an admitted unit or the
/// `fraction` selector, which is a converter target in its own right.
fn can_start_operand(token: Token, input: &str) -> bool {
    match token.kind {
        TokenKind::Number(_) | TokenKind::LParen => true,
        TokenKind::Ident => {
            token.span.text(input) == FRACTION_SELECTOR || is_unit_name(token, input)
        }
        _ => false,
    }
}

/// Whether a region is the bare `fraction` name, the only form the selector takes.
fn is_fraction_selector(tokens: &[Token], input: &str) -> bool {
    matches!(tokens, [token] if token.span.text(input) == FRACTION_SELECTOR)
}

/// Where the conversion connector of `tokens` sits, if the region has one.
///
/// `to` and `as` are always connectors, and the first one splits. `in` is
/// contextual, because it is also the inch, and three readings compete for it.
/// The strongest is a converter after a quantity that already carries a unit
/// (`1 m in cm`, and `1 m in in` where the target is the inch itself), then a
/// lone trailing `in` after an existing unit, which has no target to introduce
/// (`1 m in` and `1 in in` are incomplete conversions), then a converter after a
/// bare number, which is the only reading left for `1 in cm`.
///
/// The last candidate of the winning class wins, which is what keeps the earlier
/// `in` of `1 in in cm` a unit, while `1 in` stays an inch because a trailing
/// `in` needs a unit name before it.
fn find_connector(tokens: &[Token], input: &str) -> Option<(usize, Span)> {
    if let Some(found) = tokens
        .iter()
        .enumerate()
        .find_map(|(index, token)| is_hard_connector(*token, input).then_some((index, token.span)))
    {
        return Some(found);
    }
    let mut unit_bearing = None;
    let mut converting = None;
    let mut trailing = None;
    for (index, token) in tokens.iter().enumerate() {
        if token.span.text(input) != "in" {
            continue;
        }
        let before = index.checked_sub(1).and_then(|at| tokens.get(at)).copied();
        let after = tokens.get(index + 1).copied();
        let ends_operand = before.is_some_and(|token| can_end_operand(token, input));
        let starts_operand = after.is_some_and(|token| can_start_operand(token, input));
        if ends_operand && starts_operand {
            converting = Some((index, token.span));
            if before.is_some_and(|token| ends_unit_bearing(token, input)) {
                unit_bearing = Some((index, token.span));
            }
        } else if before.is_some_and(|token| is_unit_name(token, input)) {
            trailing = Some((index, token.span));
        }
    }
    unit_bearing.or(trailing).or(converting)
}

/// A conversion chain: the source expression and the regions after it.
struct Chain<'a> {
    /// The tokens of the expression being converted.
    source: &'a [Token],
    /// Every conversion target, with the span of the connector that introduced it.
    targets: Vec<(&'a [Token], Span)>,
}

/// Split the token stream into the source expression and the conversion chain
/// that follows it.
///
/// Each connector contributes one step, and both sides of a split are resolved
/// again, so the chain is left-associative and a region may itself hold
/// conversions: `1 m in cm to mm` is `((1 m in cm) to mm)`. Every step but the
/// first carries the span of the connector that introduced it, which is where its
/// conversion instruction points.
fn split_chain<'a>(tokens: &'a [Token], input: &str) -> Result<Chain<'a>, GrammarError> {
    let mut pending: Vec<(&'a [Token], Option<Span>)> = vec![(tokens, None)];
    let mut source: Option<&'a [Token]> = None;
    let mut targets: Vec<(&'a [Token], Span)> = Vec::new();
    while let Some((region, connector)) = pending.pop() {
        let Some((index, span)) = find_connector(region, input) else {
            match connector {
                None => source = Some(region),
                Some(span) => targets.push((region, span)),
            };
            continue;
        };
        if index == 0 {
            return Err(GrammarError::UnexpectedToken {
                span,
                expected: "an operand",
            });
        }
        let left = region.get(..index).unwrap_or(&[]);
        let right = region.get(index + 1..).unwrap_or(&[]);
        if right.is_empty() {
            return Err(GrammarError::UnexpectedEnd {
                expected: "a conversion target",
            });
        }
        // The right region comes later in the chain, so it is pushed first and
        // the left one is resolved on top of it.
        pending.push((right, Some(span)));
        pending.push((left, connector));
    }
    Ok(Chain {
        source: source.unwrap_or(&[]),
        targets,
    })
}

/// Compile `input` to a flat postfix program.
///
/// The program has at most one instruction per token plus one per conversion, so
/// it is bounded by [`MAX_TOKENS`], and building it uses one explicit operator
/// stack per region. Prefix chains, power chains and unit suffixes therefore
/// consume token budget, not stack depth, and the chain itself is resolved with a
/// work list rather than by recursion. A format selector contributes no
/// instruction, because presentation is not part of the program: a `fraction`
/// region is taken out before compiling and reported alongside, so a caller that
/// needs the selected rendering asks [`eval_with_format`].
pub fn to_postfix(input: &str) -> Result<Vec<Instr>, GrammarError> {
    compile_input(input).map(|(program, _)| program)
}

/// Lex and compile `input`, also reporting the display mode it selected.
///
/// The chain is resolved before anything is compiled: the source is compiled as
/// one expression, each region after a connector is compiled as a conversion
/// target, and every connector contributes one `Convert` instruction, so the
/// conversions apply left to right. A region that is exactly `fraction` is not a
/// conversion but the reduced-fraction selector: it sets the rendering of the
/// whole result, contributes no instruction, and leaves the regions after it to
/// convert the value the ones before it produced.
fn compile_input(input: &str) -> Result<(Vec<Instr>, FormatMode), GrammarError> {
    let tokens = tokenize(input)?;
    if tokens.is_empty() {
        return Err(GrammarError::EmptyExpression);
    }
    let chain = split_chain(&tokens, input)?;
    let mut program = compile(chain.source, input, None)?;
    let mut format = FormatMode::Auto;
    for (region, span) in chain.targets {
        if is_fraction_selector(region, input) {
            format = FormatMode::Fraction;
            continue;
        }
        let mut display = TargetDisplay::new();
        program.extend(compile(region, input, Some(&mut display))?);
        program.push(Instr {
            kind: InstrKind::Convert {
                written: display.finish(),
            },
            span,
        });
    }
    Ok((program, format))
}

/// The factors a conversion target wrote, read from its text as it is compiled.
///
/// A target is compiled like any other expression, so its written factors cannot
/// simply be taken in token order: `m/(s*s)` writes both seconds in a denominator
/// and `h/h` writes one of the two there, and a group inherits the `/` scope it
/// was opened in. This keeps one entry per written factor, signed by the scope it
/// sits in, and gives up -- leaving no written factors, so the result displays the
/// canonical unit -- when the target is more than a product or quotient of
/// factors: an addition, or a power of a group, names no ordered factor list.
struct TargetDisplay {
    /// One entry per written factor, in written order.
    factors: Vec<WrittenFactor>,
    /// For each open `(`: how many factors came before it, and whether the level
    /// it was opened in is a denominator.
    groups: Vec<(usize, bool)>,
    /// Whether the factors written at the current level are denominators.
    denominator: bool,
    /// Whether this is a written product or quotient at all.
    faithful: bool,
}

impl TargetDisplay {
    /// A display that has recorded nothing yet.
    fn new() -> TargetDisplay {
        TargetDisplay {
            factors: Vec::new(),
            groups: Vec::new(),
            denominator: false,
            faithful: true,
        }
    }

    /// Record one written factor, signed by the scope it sits in.
    fn push_factor(&mut self, unit: UnitId, spelling: &'static str, exponent: i32) {
        let exponent = if self.denominator {
            -exponent
        } else {
            exponent
        };
        self.factors.push(WrittenFactor {
            unit,
            spelling,
            exponent,
        });
    }

    /// A `*`, or the implicit multiplication of a unit suffix: the next factors
    /// are numerators again.
    fn multiply(&mut self) {
        self.denominator = false;
    }

    /// A `/`: the next factors are denominators.
    fn divide(&mut self) {
        self.denominator = true;
    }

    /// A `(`: the group starts as a numerator, whatever scope it sits in.
    fn open_group(&mut self) {
        self.groups.push((self.factors.len(), self.denominator));
        self.denominator = false;
    }

    /// A `)`: a group opened in a denominator signs everything it wrote.
    fn close_group(&mut self) {
        let Some((start, outer_denominator)) = self.groups.pop() else {
            // The unmatched `)` is reported as a syntax error by the compiler.
            self.faithful = false;
            return;
        };
        if outer_denominator {
            for factor in self.factors.iter_mut().skip(start) {
                factor.exponent = -factor.exponent;
            }
        }
        self.denominator = outer_denominator;
    }

    /// The target is more than a product or quotient of factors.
    fn give_up(&mut self) {
        self.faithful = false;
    }

    /// The factors the display keeps, in written order.
    fn finish(self) -> Written {
        if !self.faithful {
            return Written::NONE;
        }
        Written::from_factors(&self.factors)
    }
}

/// Compile one token slice into a postfix program that leaves exactly one value.
///
/// `target` marks a conversion target: it is where the written form of a unit
/// factor is a rule of its own, so an explicit power past the cap is a syntax
/// error and every factor it names, at any exponent, is recorded for the display.
fn compile(
    tokens: &[Token],
    input: &str,
    mut target: Option<&mut TargetDisplay>,
) -> Result<Vec<Instr>, GrammarError> {
    let mut program: Vec<Instr> = Vec::with_capacity(tokens.len());
    let mut stack: Vec<Pending> = Vec::new();
    let mut depth = 0usize;
    let mut expect_operand = true;
    let mut index = 0usize;
    while let Some(&token) = tokens.get(index) {
        let span = token.span;
        match token.kind {
            TokenKind::Number(value) => {
                if !expect_operand {
                    return Err(GrammarError::UnexpectedToken {
                        span,
                        expected: "an operator",
                    });
                }
                program.push(Instr {
                    kind: InstrKind::Push(value),
                    span,
                });
                expect_operand = false;
            }
            TokenKind::LParen => {
                // No implicit multiplication, so a `(` may not follow an operand.
                if !expect_operand {
                    return Err(GrammarError::UnexpectedToken {
                        span,
                        expected: "an operator",
                    });
                }
                depth += 1;
                if depth > MAX_NESTING_DEPTH {
                    return Err(GrammarError::NestingTooDeep {
                        limit: MAX_NESTING_DEPTH,
                    });
                }
                stack.push(Pending {
                    op: StackOp::LParen,
                    span,
                });
                if let Some(target) = target.as_mut() {
                    target.open_group();
                }
            }
            TokenKind::RParen => {
                if expect_operand {
                    return Err(GrammarError::UnexpectedToken {
                        span,
                        expected: "an operand",
                    });
                }
                loop {
                    match stack.pop() {
                        Some(Pending {
                            op: StackOp::LParen,
                            ..
                        }) => break,
                        Some(pending) => emit(&mut program, pending),
                        None => {
                            return Err(GrammarError::UnexpectedCloseParenthesis { span });
                        }
                    }
                }
                depth -= 1;
                if let Some(target) = target.as_mut() {
                    target.close_group();
                }
            }
            TokenKind::Plus | TokenKind::Minus => {
                let is_plus = matches!(token.kind, TokenKind::Plus);
                if expect_operand {
                    // Prefix operators never pop: they apply to the whole
                    // operand that follows, which is how `-2^2` keeps its sign
                    // outside the power.
                    let op = if is_plus {
                        StackOp::UnaryPlus
                    } else {
                        StackOp::UnaryMinus
                    };
                    stack.push(Pending { op, span });
                } else {
                    let op = if is_plus { StackOp::Add } else { StackOp::Sub };
                    push_binary(&mut program, &mut stack, op, span);
                    expect_operand = true;
                    if let Some(target) = target.as_mut() {
                        // An addition or subtraction is not a product of factors.
                        target.give_up();
                    }
                }
            }
            TokenKind::Star | TokenKind::Slash | TokenKind::Caret => {
                if expect_operand {
                    return Err(GrammarError::UnexpectedToken {
                        span,
                        expected: "an operand",
                    });
                }
                // The arm admits exactly these three operators.
                let op = match token.kind {
                    TokenKind::Star => StackOp::Mul,
                    TokenKind::Slash => StackOp::Div,
                    _ => StackOp::Pow,
                };
                if let Some(target) = target.as_mut() {
                    match token.kind {
                        TokenKind::Star => target.multiply(),
                        TokenKind::Slash => target.divide(),
                        // A power of a whole operand is not a written factor.
                        _ => target.give_up(),
                    }
                }
                push_binary(&mut program, &mut stack, op, span);
                expect_operand = true;
            }
            TokenKind::Ident => {
                let name = span.text(input);
                // `to` and `as` are conversion keywords only; the chain split
                // takes every connector, so a leftover one sits inside a
                // parenthesis or follows a connector with nothing between.
                if matches!(name, "to" | "as") {
                    return Err(GrammarError::UnexpectedToken {
                        span,
                        expected: "a unit",
                    });
                }
                let id = UnitId::resolve(name).ok_or(GrammarError::UnknownUnit { span })?;
                if !expect_operand {
                    // A name after an operand multiplies implicitly, at the
                    // `*` and `/` level: `1/3 kg` is `(1/3) kg` and `1m/1s`
                    // chains as `1 m s`, while `1m/(1s)` is `1 m / s`.
                    push_binary(&mut program, &mut stack, StackOp::UnitMul, span);
                    if let Some(target) = target.as_mut() {
                        target.multiply();
                    }
                }
                program.push(Instr {
                    kind: InstrKind::PushUnit(id),
                    span,
                });
                expect_operand = false;
                let power = unit_power(tokens, index + 1);
                if let Some(slot) = target.as_mut() {
                    // A conversion target's explicit powers are limited where they
                    // are written, and every factor it names -- at any exponent,
                    // zero included -- is part of the requested display, in the
                    // order it was written.
                    let (exponent, exponent_span) = match power {
                        Some((exponent, exponent_span, ..)) => (exponent, exponent_span),
                        None => (Rational::ONE, span),
                    };
                    if exponent.numerator().unsigned_abs() > MAX_POW_EXPONENT as u128 {
                        return Err(GrammarError::UnexpectedToken {
                            span: exponent_span,
                            expected: "a unit exponent",
                        });
                    }
                    let spelling = id.spelling(name).unwrap_or_else(|| id.symbol());
                    slot.push_factor(id, spelling, exponent.numerator() as i32);
                }
                if let Some((exponent, exponent_span, caret_span, consumed)) = power {
                    // An integer exponent after a unit belongs to the unit, so
                    // `3 m^2` is `3 * (m^2)`. The instructions are emitted in
                    // place, which is why the suffix does not need the operator
                    // stack at all.
                    program.push(Instr {
                        kind: InstrKind::Push(exponent),
                        span: exponent_span,
                    });
                    program.push(Instr {
                        kind: InstrKind::Pow,
                        span: caret_span,
                    });
                    index += consumed;
                }
            }
        }
        index += 1;
    }
    if expect_operand {
        return Err(GrammarError::UnexpectedEnd {
            expected: "an operand",
        });
    }
    while let Some(pending) = stack.pop() {
        if matches!(pending.op, StackOp::LParen) {
            return Err(GrammarError::UnclosedParenthesis { span: pending.span });
        }
        emit(&mut program, pending);
    }
    Ok(program)
}

/// Read an integer unit exponent (`^ [+] integer`) starting at `start`.
///
/// Returns the exponent, the spans of the exponent and of the caret, and how many
/// tokens the suffix used. A parenthesised or fractional exponent is not part of
/// a unit suffix and is left to the ordinary power operator, which applies to the
/// unit factor because `^` binds tighter than the implicit multiplication: `3 m^2`
/// and `3 m^(2)` both square the unit, while a group squares the whole term, so
/// `(3 m)^2` is `9 m^2`. The written exponent is read here and interpreted by the
/// caller, which is what lets a conversion target treat it as part of the display
/// (at zero) or as a limit of the written form (past the cap).
fn unit_power(tokens: &[Token], start: usize) -> Option<(Rational, Span, Span, usize)> {
    let caret = *tokens.get(start)?;
    if !matches!(caret.kind, TokenKind::Caret) {
        return None;
    }
    let mut cursor = start + 1;
    let mut negative = false;
    match tokens.get(cursor).map(|token| token.kind) {
        Some(TokenKind::Plus) => cursor += 1,
        Some(TokenKind::Minus) => {
            negative = true;
            cursor += 1;
        }
        _ => {}
    }
    let number = *tokens.get(cursor)?;
    let value = match number.kind {
        TokenKind::Number(value) => value,
        _ => return None,
    };
    if !value.is_integer() {
        return None;
    }
    let exponent = if negative { -value } else { value };
    Some((exponent, number.span, caret.span, cursor + 1 - start))
}

/// Evaluate a postfix program with one explicit value stack.
///
/// Values are quantities over the stage-one exact rational core, so every
/// operation is checked and a failure is reported at the instruction that
/// produced it. A power exponent must be a plain whole number with
/// `|exponent| <= MAX_POWER_EXPONENT`, and a zero coefficient at exponent zero is
/// the core's [`RationalError::ZeroToThePowerOfZero`], reported here as
/// [`GrammarError::Arithmetic`] at the operator.
pub fn eval_program(program: &[Instr]) -> Result<Quantity, GrammarError> {
    eval_program_detailed(program).map_err(EvalFailure::into_grammar_error)
}

/// Evaluate a postfix program, keeping the operand units of an incompatible
/// operation.
///
/// This is [`eval_program`] with a wider failure type: every failure it reports
/// is one [`eval_program`] reports, except that an incompatible `+`, `-` or
/// conversion also names the two units, so a caller can reproduce the reference
/// diagnostic without re-reading the input.
pub fn eval_program_detailed(program: &[Instr]) -> Result<Quantity, EvalFailure> {
    let mut values: Vec<Quantity> = Vec::new();
    for instr in program {
        match instr.kind {
            InstrKind::Push(value) => values.push(Quantity::number(value)),
            InstrKind::PushUnit(id) => values.push(Quantity::from_unit(id)),
            InstrKind::Neg => {
                let value = pop_value(&mut values, instr.span)?;
                values.push(value.negated());
            }
            InstrKind::Add
            | InstrKind::Sub
            | InstrKind::Mul
            | InstrKind::Div
            | InstrKind::Pow
            | InstrKind::Convert { .. } => {
                let rhs = pop_value(&mut values, instr.span)?;
                let lhs = pop_value(&mut values, instr.span)?;
                // A conversion target keeps the factors it was written with --
                // order, repeats, spellings and zero-power factors -- both in the
                // result and in the operands a failure names.
                let rhs = match instr.kind {
                    InstrKind::Convert { written } => rhs.with_written(written),
                    _ => rhs,
                };
                let result = match instr.kind {
                    InstrKind::Pow => {
                        let exponent = power_exponent(rhs, instr.span)?;
                        lhs.checked_pow(exponent)
                    }
                    InstrKind::Add => lhs.checked_add(rhs),
                    InstrKind::Sub => lhs.checked_sub(rhs),
                    InstrKind::Mul => lhs.checked_mul(rhs),
                    InstrKind::Div => lhs.checked_div(rhs),
                    InstrKind::Convert { .. } => lhs.convert_to(rhs),
                    InstrKind::Push(_) | InstrKind::PushUnit(_) | InstrKind::Neg => {
                        return Err(GrammarError::MalformedProgram { span: instr.span }.into())
                    }
                };
                match result {
                    Ok(value) => values.push(value),
                    Err(QuantityError::IncompatibleUnits) => {
                        // `+` and `-` would have to convert their right operand
                        // into the left one's unit; a conversion rewrites its
                        // left operand into the target's. So the operand that
                        // would have to change is the right one for `+`/`-` and
                        // the left one for a conversion, which is the direction
                        // the reference diagnostic names first.
                        let (source, target) = if matches!(instr.kind, InstrKind::Convert { .. }) {
                            (lhs, rhs)
                        } else {
                            (rhs, lhs)
                        };
                        return Err(EvalFailure::IncompatibleUnits {
                            span: instr.span,
                            source: Box::new(source),
                            target: Box::new(target),
                        });
                    }
                    Err(error) => {
                        return Err(EvalFailure::Grammar(quantity_error(instr.span, error)))
                    }
                }
            }
        }
    }
    let span = program.last().map_or(Span::new(0, 0), |instr| instr.span);
    match pop_value(&mut values, span) {
        Ok(value) if values.is_empty() => Ok(value),
        Ok(_) => Err(GrammarError::MalformedProgram { span }.into()),
        Err(_) => Err(GrammarError::EmptyExpression.into()),
    }
}

/// Pop one operand, reporting a malformed program when the stack is empty.
fn pop_value(values: &mut Vec<Quantity>, span: Span) -> Result<Quantity, GrammarError> {
    values.pop().ok_or(GrammarError::MalformedProgram { span })
}

/// Report a quantity failure at the instruction that caused it.
fn quantity_error(span: Span, error: QuantityError) -> GrammarError {
    match error {
        QuantityError::Arithmetic(error) => GrammarError::Arithmetic { span, error },
        QuantityError::UnitExponentOutOfRange => GrammarError::UnitExponentOutOfRange { span },
        QuantityError::IncompatibleUnits => GrammarError::IncompatibleUnits { span },
    }
}

/// Read a power exponent, which must be a plain whole number within the cap.
fn power_exponent(value: Quantity, span: Span) -> Result<i32, GrammarError> {
    if !value.is_dimensionless() {
        return Err(GrammarError::ExponentWithUnit { span });
    }
    let value = value.value();
    if !value.is_integer() {
        return Err(GrammarError::NonIntegerExponent {
            span,
            exponent: value,
        });
    }
    let exponent = value.numerator();
    if exponent.unsigned_abs() > MAX_POW_EXPONENT as u128 {
        return Err(GrammarError::ExponentOutOfRange { span, exponent });
    }
    Ok(exponent as i32)
}

/// Lex, compile and evaluate `input`, consuming it completely, and report the
/// rendering its input selected.
///
/// The mode is [`FormatMode::Auto`] unless the input ended with `to fraction`,
/// `as fraction` or `in fraction`, which selects [`FormatMode::Fraction`]. The
/// quantity is the same either way: the selector changes no coefficient and no
/// unit, so a caller keeps the exact amount and the display unit and chooses the
/// number format with [`format_quantity_with`].
///
/// Every stage is bounded: input bytes, tokens, parenthesis nesting, power
/// exponents, unit exponents and exact scale factors, so the work is finite for
/// any input the grammar accepts.
pub fn eval_with_format(input: &str) -> Result<(Quantity, FormatMode), GrammarError> {
    let (program, format) = compile_input(input)?;
    Ok((eval_program(&program)?, format))
}

/// Lex, compile and evaluate `input`, consuming it completely.
///
/// This is [`eval_with_format`] with the rendering mode dropped, for the ordinary
/// case where the input selects no format.
pub fn eval(input: &str) -> Result<Quantity, GrammarError> {
    eval_with_format(input).map(|(value, _)| value)
}

/// Lex, compile, evaluate and render `input` in the mode it selected.
///
/// The text is [`format_quantity_with`] of the result, so `1/3 kg to fraction` is
/// `1/3 kg` while the same input without the selector is
/// `approx. 0.3333333333 kg`.
pub fn eval_display(input: &str) -> Result<String, GrammarError> {
    let (value, format) = eval_with_format(input)?;
    Ok(format_quantity_with(&value, format))
}

/// Lex, compile, evaluate and render `input`, keeping an incompatible
/// operation's operand units in the failure.
///
/// This is [`eval_display`] with [`EvalFailure`] as its error type, which is
/// what the command-line interface renders; the text on success is identical.
pub fn eval_display_detailed(input: &str) -> Result<String, EvalFailure> {
    let (program, format) = compile_input(input)?;
    let value = eval_program_detailed(&program)?;
    Ok(format_quantity_with(&value, format))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unit::Unit;

    fn spans(input: &str) -> Vec<(TokenKind, Span)> {
        tokenize(input)
            .expect("input should lex")
            .into_iter()
            .map(|token| (token.kind, token.span))
            .collect()
    }

    #[test]
    fn token_spans_cover_byte_offsets_without_whitespace() {
        assert_eq!(
            spans(" 12 + 3"),
            vec![
                (
                    TokenKind::Number(Rational::from_integer(12).unwrap()),
                    Span::new(1, 3)
                ),
                (TokenKind::Plus, Span::new(4, 5)),
                (
                    TokenKind::Number(Rational::from_integer(3).unwrap()),
                    Span::new(6, 7)
                ),
            ]
        );
    }

    #[test]
    fn longest_operator_wins() {
        assert_eq!(
            spans("2**3"),
            vec![
                (
                    TokenKind::Number(Rational::from_integer(2).unwrap()),
                    Span::new(0, 1)
                ),
                (TokenKind::Caret, Span::new(1, 3)),
                (
                    TokenKind::Number(Rational::from_integer(3).unwrap()),
                    Span::new(3, 4)
                ),
            ]
        );
        assert_eq!(spans("2***3")[1], (TokenKind::Caret, Span::new(1, 3)));
        assert_eq!(spans("2***3")[2], (TokenKind::Star, Span::new(3, 4)));
    }

    #[test]
    fn a_literal_has_to_finish_its_own_parts() {
        assert_eq!(tokenize("1e3").unwrap().len(), 1);
        assert_eq!(tokenize("1e+3").unwrap().len(), 1);
        assert_eq!(tokenize("1.5").unwrap().len(), 1);
        // A point or an exponent marker opens a part of the literal that has to
        // be finished, so the whole written form is rejected instead of being
        // completed or split into a number and a name.
        for (source, span, error) in [
            ("3.", Span::new(0, 2), ParseError::MissingDigits),
            ("1.e3", Span::new(0, 2), ParseError::MissingDigits),
            ("1e", Span::new(0, 2), ParseError::MalformedExponent),
            ("1e+", Span::new(0, 3), ParseError::MalformedExponent),
            ("1E-", Span::new(0, 3), ParseError::MalformedExponent),
            ("1e+x", Span::new(0, 3), ParseError::MalformedExponent),
        ] {
            assert_eq!(
                tokenize(source).unwrap_err(),
                GrammarError::InvalidNumber { span, error },
                "input {source:?}"
            );
        }
    }

    #[test]
    fn unit_suffixes_compile_to_a_unit_factor() {
        let tokens = tokenize("3 m^2").expect("names are lexed");
        assert_eq!(tokens.len(), 4);
        assert_eq!(tokens[1].kind, TokenKind::Ident);
        assert_eq!(tokens[1].span, Span::new(2, 3));
        let metre = UnitId::resolve("m").expect("m is admitted");
        let program = to_postfix("3 m^2").expect("a unit suffix is part of this stage");
        assert_eq!(
            program.iter().map(|instr| instr.kind).collect::<Vec<_>>(),
            vec![
                InstrKind::Push(Rational::from_integer(3).unwrap()),
                InstrKind::PushUnit(metre),
                InstrKind::Push(Rational::from_integer(2).unwrap()),
                InstrKind::Pow,
                InstrKind::Mul,
            ]
        );
        // The exponent belongs to the unit, so the product is 3 m^2 and never
        // (3 m)^2, which the value and the square exponent both show.
        assert_eq!(
            eval("3 m^2").map(|quantity| quantity.value()),
            Ok(Rational::from_integer(3).unwrap())
        );
        assert_eq!(
            eval("3 m^2").map(|quantity| quantity.unit()),
            Ok(Unit::single(metre).checked_pow(2).unwrap())
        );
        assert_eq!(
            eval("(3 m)^2").map(|quantity| quantity.value()),
            Ok(Rational::from_integer(9).unwrap())
        );
    }

    #[test]
    fn conversions_compile_to_a_convert_instruction() {
        let program = to_postfix("1 m to cm").expect("conversion should compile");
        assert!(matches!(
            program.last().map(|instr| instr.kind),
            Some(InstrKind::Convert { .. })
        ));
        assert_eq!(
            program.last().map(|instr| instr.span),
            Some(Span::new(4, 6))
        );
        // The target is compiled to its own single value, so the program is one
        // instruction per token plus the conversion.
        assert_eq!(program.len(), tokenize("1 m to cm").unwrap().len() + 1);
    }

    #[test]
    fn a_chain_compiles_one_conversion_per_connector() {
        let program = to_postfix("1 m in cm in mm").expect("a chain should compile");
        let conversions: Vec<Span> = program
            .iter()
            .filter(|instr| matches!(instr.kind, InstrKind::Convert { .. }))
            .map(|instr| instr.span)
            .collect();
        // Left to right: the inch connector of `1 m in cm`, then the one that
        // converts the result to millimetres.
        assert_eq!(conversions, vec![Span::new(4, 6), Span::new(10, 12)]);
        // Each step applies to what the steps before it produced.
        assert_eq!(eval_display("1 m in cm in mm"), Ok(String::from("1000 mm")));
        // A selector is a region of its own and contributes no instruction.
        let selected = to_postfix("1/3 m to fraction to cm").expect("a chain should compile");
        assert_eq!(
            selected
                .iter()
                .filter(|instr| matches!(instr.kind, InstrKind::Convert { .. }))
                .count(),
            1
        );
        assert_eq!(
            eval_display("1/3 m to fraction to cm"),
            Ok(String::from("100/3 cm"))
        );
    }

    #[test]
    fn a_target_may_name_a_zero_power_factor() {
        assert_eq!(eval_display("1 m to cm^0*m"), Ok(String::from("1 cm^0 m")));
        // The factor is inert, so the conversion is the one to the metre.
        let converted = eval("1 m to cm^0*m").expect("a zero-power factor is admitted");
        assert_eq!(converted.value(), Rational::ONE);
        assert_eq!(converted.unit().scale(), Ok(Rational::ONE));
        assert_eq!(
            converted.unit().dimension(),
            Unit::single(UnitId::resolve("m").unwrap()).dimension()
        );
        // An explicit power past the cap is a limit of the written form in a
        // target, where the same power in the source is an exponent failure.
        assert_eq!(
            to_postfix("1 m to m^33"),
            Err(GrammarError::UnexpectedToken {
                span: Span::new(9, 11),
                expected: "a unit exponent"
            })
        );
        assert_eq!(
            eval("1 m^33"),
            Err(GrammarError::ExponentOutOfRange {
                span: Span::new(3, 4),
                exponent: 33
            })
        );
    }

    #[test]
    fn a_target_keeps_the_factors_it_wrote() {
        // The written factors travel in the conversion instruction, in written
        // order, signed by the `/` scopes they sit in.
        let written = |input: &str| match to_postfix(input).as_deref() {
            Ok(
                [.., Instr {
                    kind: InstrKind::Convert { written },
                    ..
                }],
            ) => written
                .factors()
                .map(|factor| (factor.spelling, factor.exponent))
                .collect::<Vec<_>>(),
            other => panic!("{input:?} should end in one conversion, got {other:?}"),
        };
        assert_eq!(written("1 m to cm"), vec![("cm", 1)]);
        assert_eq!(written("1 m^2 to cm*cm"), vec![("cm", 1), ("cm", 1)]);
        assert_eq!(written("1 to h/h"), vec![("h", 1), ("h", -1)]);
        assert_eq!(written("1 m to cm^0*m"), vec![("cm", 0), ("m", 1)]);
        assert_eq!(written("1 m/s to km/h"), vec![("km", 1), ("h", -1)]);
        assert_eq!(
            written("1 m to m/(s*s)"),
            vec![("m", 1), ("s", -1), ("s", -1)]
        );
        assert_eq!(written("1 m to 1/(2 cm)"), vec![("cm", -1)]);
        // A factor written inside a group of a denominator is signed with it.
        assert_eq!(
            written("1 m/s to m*s/(s*s)"),
            vec![("m", 1), ("s", 1), ("s", -1), ("s", -1)]
        );
        // A target that is more than a product of factors keeps no written form
        // and displays its canonical unit instead.
        assert_eq!(written("1 m to cm+cm"), Vec::new());
        assert_eq!(written("1 m to (m/s)^2"), Vec::new());
        assert_eq!(eval_display("1 m to cm+cm"), Ok(String::from("50 cm")));
        // The two that the brief pins are displayed as written, while the unit
        // they fold into is the canonical one.
        assert_eq!(
            eval_display("1 m^2 to cm*cm"),
            Ok(String::from("10000 cm cm"))
        );
        assert_eq!(
            eval("1 m^2 to cm*cm").map(|quantity| quantity.unit().to_string()),
            Ok(String::from("cm^2"))
        );
    }

    #[test]
    fn the_connector_is_only_a_keyword_in_conversion_position() {
        // `in` before an operand is the inch; between two operands it converts.
        assert_eq!(
            eval("1 in").map(|quantity| quantity.unit()),
            Ok(Unit::single(UnitId::resolve("in").unwrap()))
        );
        let program = to_postfix("1 m in cm").expect("`in` converts between operands");
        assert!(matches!(
            program.last().map(|instr| instr.kind),
            Some(InstrKind::Convert { .. })
        ));
        assert_eq!(
            program.last().map(|instr| instr.span),
            Some(Span::new(4, 6))
        );
        assert_eq!(
            to_postfix("1 m to"),
            Err(GrammarError::UnexpectedEnd {
                expected: "a conversion target"
            })
        );
        assert_eq!(
            to_postfix("to cm"),
            Err(GrammarError::UnexpectedToken {
                span: Span::new(0, 2),
                expected: "an operand"
            })
        );
        // A chain converts again, rather than reading the second connector as a
        // unit of the first target.
        assert_eq!(eval_display("1 m to cm to mm"), Ok(String::from("1000 mm")));
        assert_eq!(eval_display("1 m as cm in mm"), Ok(String::from("1000 mm")));
        // A trailing `in` after a unit name is the connector without a target.
        assert_eq!(
            to_postfix("1 m in"),
            Err(GrammarError::UnexpectedEnd {
                expected: "a conversion target"
            })
        );
        assert_eq!(
            to_postfix("1 in in"),
            Err(GrammarError::UnexpectedEnd {
                expected: "a conversion target"
            })
        );
        // A number before `in` leaves it the inch, so an inch operand survives.
        assert_eq!(
            eval("1 in").map(|quantity| quantity.unit()),
            Ok(Unit::single(UnitId::resolve("in").unwrap()))
        );
        // A quantity that already carries a unit converts even when the target
        // is the inch itself: the converter reading is the stronger one, so the
        // connective `in` wins over the trailing one.
        assert_eq!(
            eval_display("1 m in in"),
            Ok(String::from("approx. 39.3700787402 inches"))
        );
        assert_eq!(eval_display("1 ft in in"), Ok(String::from("12 inches")));
        // The same reading after a group, which is unit-bearing as well.
        assert_eq!(eval_display("(1 m) in cm"), Ok(String::from("100 cm")));
        // A number before `in` followed by a unit is still a converter, which is
        // the only reading `1 in cm` has left.
        assert_eq!(
            eval("1 in cm"),
            Err(GrammarError::IncompatibleUnits {
                span: Span::new(2, 4)
            })
        );
    }

    #[test]
    fn prefix_chains_compile_flat() {
        let input = format!("{}1", "-".repeat(1023));
        let program = to_postfix(&input).expect("1024 tokens is within the budget");
        assert_eq!(program.len(), 1024);
        assert_eq!(program[0].kind, InstrKind::Push(Rational::ONE));
        assert!(program[1..]
            .iter()
            .all(|instr| instr.kind == InstrKind::Neg));
    }

    #[test]
    fn power_chains_compile_flat_and_bounded() {
        let input = vec!["1"; 512].join("^");
        let program = to_postfix(&input).expect("1023 tokens is within the budget");
        assert_eq!(program.len(), 1023);
        assert_eq!(eval_program(&program), Ok(Quantity::number(Rational::ONE)));
    }

    #[test]
    fn parentheses_do_not_add_instructions() {
        let program = to_postfix("((((1))))").expect("nested operand should parse");
        assert_eq!(program.len(), 1);
    }

    #[test]
    fn unary_plus_is_the_identity() {
        let program = to_postfix("+-+1").expect("sign chain should parse");
        assert_eq!(program.len(), 2);
        assert_eq!(program[0].kind, InstrKind::Push(Rational::ONE));
        assert_eq!(program[1].kind, InstrKind::Neg);
    }

    #[test]
    fn empty_program_reports_empty_expression() {
        assert_eq!(eval_program(&[]), Err(GrammarError::EmptyExpression));
    }

    #[test]
    fn hand_built_programs_report_malformed_sequences() {
        let span = Span::new(0, 1);
        assert_eq!(
            eval_program(&[Instr {
                kind: InstrKind::Neg,
                span
            }]),
            Err(GrammarError::MalformedProgram { span })
        );
        assert_eq!(
            eval_program(&[
                Instr {
                    kind: InstrKind::Push(Rational::ONE),
                    span
                },
                Instr {
                    kind: InstrKind::Push(Rational::ONE),
                    span
                },
            ]),
            Err(GrammarError::MalformedProgram { span })
        );
    }

    #[test]
    fn the_fraction_selector_is_stripped_from_the_program() {
        // The selector names a rendering, not an operation, so the program is
        // exactly the one the remaining tokens compile to.
        assert_eq!(
            to_postfix("(1/3) kg to fraction").expect("selector should compile"),
            to_postfix("(1/3) kg").expect("the source alone should compile")
        );
        assert_eq!(
            eval_with_format("(1/3) kg to fraction").map(|(_, format)| format),
            Ok(FormatMode::Fraction)
        );
        assert_eq!(
            eval_with_format("(1/3) kg").map(|(_, format)| format),
            Ok(FormatMode::Auto)
        );
        // The value and the unit are untouched; only the text changes.
        assert_eq!(
            eval_display("(1/3) kg to fraction"),
            Ok("1/3 kg".to_string())
        );
        assert_eq!(
            eval_display("(1/3) kg"),
            Ok("approx. 0.3333333333 kg".to_string())
        );
        // A unit suffix multiplies at the `*` and `/` level, so `1/3 kg`
        // without parentheses is one third *of* a kilogram; the selector only
        // changes its rendering.
        let third_kg = Quantity::new(
            Rational::new(1, 3).expect("1/3 is representable"),
            Unit::single(UnitId::resolve("kg").expect("kg is admitted")),
        )
        .expect("unit is in range");
        assert_eq!(
            eval("1/3 kg to fraction"),
            Ok(third_kg),
            "the selector must not change the value"
        );
        assert_eq!(eval_display("1/3 kg to fraction"), Ok("1/3 kg".to_string()));
        // The parenthesised spelling is the same amount.
        assert_eq!(eval("(1/3) kg"), eval("1/3 kg"));
    }

    #[test]
    fn the_fraction_selector_is_a_bare_converter_target() {
        // Anything but the bare name is not a selector, because `fraction` is not
        // an admitted unit: a product, a quotient or a power spelled with it is an
        // unknown name at that factor.
        for (source, span) in [
            ("1/3 kg to fraction + 1", Span::new(10, 18)),
            ("1/3 kg to fraction * 2", Span::new(10, 18)),
            ("1/3 kg to fraction^2", Span::new(10, 18)),
            ("1/3 kg to 2 fraction", Span::new(12, 20)),
        ] {
            assert_eq!(
                to_postfix(source),
                Err(GrammarError::UnknownUnit { span }),
                "input {source:?}"
            );
        }
        // A connector inside a parentheses is not a chain position at all: the
        // split leaves an unclosed group on the left, which is reported as the
        // syntax error it is.
        assert_eq!(
            to_postfix("(1/3 kg to fraction)"),
            Err(GrammarError::UnclosedParenthesis {
                span: Span::new(0, 1)
            })
        );
        assert_eq!(
            to_postfix("to fraction"),
            Err(GrammarError::UnexpectedToken {
                span: Span::new(0, 2),
                expected: "an operand"
            })
        );
        // Anywhere else `fraction` is an ordinary unknown name.
        assert_eq!(
            eval("1 m fraction"),
            Err(GrammarError::UnknownUnit {
                span: Span::new(4, 12)
            })
        );
        assert_eq!(
            eval("fraction"),
            Err(GrammarError::UnknownUnit {
                span: Span::new(0, 8)
            })
        );
    }

    #[test]
    fn zero_to_the_zero_is_reported_at_the_operator() {
        assert_eq!(
            eval("0^0"),
            Err(GrammarError::Arithmetic {
                span: Span::new(1, 2),
                error: RationalError::ZeroToThePowerOfZero,
            })
        );
        // Zero keeps its positive powers and a nonzero base keeps exponent zero.
        assert_eq!(eval("0^1").map(|value| value.value()), Ok(Rational::ZERO));
        assert_eq!(eval("2^0").map(|value| value.value()), Ok(Rational::ONE));
        assert_eq!(
            eval("0^-1"),
            Err(GrammarError::Arithmetic {
                span: Span::new(1, 2),
                error: RationalError::DivideByZero,
            })
        );
        // A unit suffix powers the unit factor, whose coefficient is one, so it
        // reaches exponent zero without a zero coefficient.
        let unit_less = eval("1 m^0").expect("a unit suffix may power to zero");
        assert_eq!(unit_less.value(), Rational::ONE);
        assert!(unit_less.is_dimensionless());
    }
}
