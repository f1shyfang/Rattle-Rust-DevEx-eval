//! `fend`: exact rational core for a unit-aware calculator.
//!
//! The bounded exact-rational number type ([`mod@rational`]), its renderer
//! ([`mod@format`]), the bounded unit layer ([`mod@unit`]) with exact scale
//! factors and length/mass/time dimension vectors, the quantity type over it
//! ([`mod@quantity`]), and the bounded ASCII expression grammar
//! ([`mod@grammar`]) that compiles expressions, unit suffixes and conversion chains
//! to a postfix program and evaluates them, with the reduced-fraction rendering
//! reachable through its bare `fraction` converter target.
//!
//! [`mod@cli`] is the command-line interface over that core: argument splitting,
//! sequential stateless batches, whole-source stdin, help and version, and the
//! translation of typed failures into the reference diagnostics.

#![forbid(unsafe_code)]

pub mod cli;
pub mod format;
pub mod grammar;
pub mod quantity;
pub mod rational;
pub mod unit;

pub use cli::{Action, Batch, CliError, Paths, MANUAL_URL, VERSION};

pub use format::{
    format, format_auto, format_fraction, FormatMode, APPROX_DECIMAL_PLACES, APPROX_PREFIX,
};
pub use grammar::{
    eval, eval_display, eval_display_detailed, eval_program, eval_program_detailed,
    eval_with_format, to_postfix, tokenize, EvalFailure, GrammarError, Instr, InstrKind, Span,
    Token, TokenKind, MAX_INPUT_BYTES, MAX_NESTING_DEPTH, MAX_POWER_EXPONENT, MAX_TOKENS,
};
pub use quantity::{format_quantity, format_quantity_with, Quantity, QuantityError};
pub use rational::{
    ParseError, Rational, RationalError, MAX_MAGNITUDE, MAX_POW_EXPONENT, MAX_SCIENTIFIC_EXPONENT,
    MAX_SIGNIFICANT_DIGITS,
};
pub use unit::{
    format_unit, format_written, Dimension, Unit, UnitDef, UnitError, UnitId, Written,
    WrittenFactor, DIMENSION_COUNT, MAX_UNIT_EXPONENT, MAX_WRITTEN_FACTORS, UNITS, UNIT_COUNT,
};
