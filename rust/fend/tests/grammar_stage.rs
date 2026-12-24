//! End-to-end checks for the expression-grammar stage, through the crate's
//! public API.
//!
//! The historical rows are `-2^2 = -4` and `2^-3 = 0.125`. The rest pins the
//! grammar's precedence, its caps and its rejections: 16 KiB of input, 1024
//! tokens, 64 levels of nesting and an absolute power exponent of 32, each
//! checked at the boundary and one step past it.
//!
//! Every expression here is unitless, so most checks compare the coefficient of
//! the quantity the grammar returns; the unit side of the language is pinned in
//! `quantity_stage.rs`. Two later additions are pinned here as well: the scalar
//! `0^0` that the comparator and the pinned reference refuse, and the
//! `to fraction` / `as fraction` / `in fraction` format selector, a bare converter
//! target whose rendering is checked through `eval_display`.

use fend::{
    eval, format_auto, to_postfix, tokenize, GrammarError, ParseError, Rational, RationalError,
    Span, TokenKind, MAX_INPUT_BYTES, MAX_NESTING_DEPTH, MAX_POWER_EXPONENT, MAX_TOKENS,
};

fn value(text: &str) -> Rational {
    evaluate(text).unwrap_or_else(|error| panic!("{text:?} should evaluate, got {error}"))
}

/// Evaluate a unitless expression and drop the (empty) unit.
fn evaluate(text: &str) -> Result<Rational, GrammarError> {
    eval(text).map(|quantity| quantity.value())
}

fn textual(text: &str) -> String {
    format_auto(&value(text))
}

/// Evaluate and render through the grammar's own display entry point.
fn display(text: &str) -> String {
    fend::eval_display(text).unwrap_or_else(|error| panic!("{text:?} should render, got {error}"))
}

fn ratio(numerator: i128, denominator: i128) -> Rational {
    Rational::new(numerator, denominator).expect("value should be representable")
}

fn arithmetic(span: Span, error: RationalError) -> GrammarError {
    GrammarError::Arithmetic { span, error }
}

#[test]
fn historical_unary_minus_is_looser_than_power() {
    // -2^2 groups as -(2^2), not (-2)^2.
    assert_eq!(value("-2^2"), ratio(-4, 1));
    assert_eq!(textual("-2^2"), "-4");
    assert_eq!(value("(-2)^2"), ratio(4, 1));
    assert_eq!(value("-2*3"), ratio(-6, 1));
    assert_eq!(value("(-2)^3"), ratio(-8, 1));
}

#[test]
fn historical_negative_exponent_is_a_reciprocal() {
    // 2^-3 groups as 2^(-3).
    assert_eq!(value("2^-3"), ratio(1, 8));
    assert_eq!(textual("2^-3"), "0.125");
    assert_eq!(value("2^(-3)"), ratio(1, 8));
    assert_eq!(value("2^+3"), ratio(8, 1));
    assert_eq!(value("2^-3^2"), ratio(1, 512));
    assert_eq!(textual("2^-3^2"), "0.001953125");
    assert_eq!(value("-2^-2"), ratio(-1, 4));
}

#[test]
fn power_is_right_associative_for_both_spellings() {
    assert_eq!(value("2^3^2"), ratio(512, 1));
    assert_eq!(value("2**3**2"), ratio(512, 1));
    assert_eq!(value("2^(3^2)"), ratio(512, 1));
    assert_eq!(value("(2^3)^2"), ratio(64, 1));
}

#[test]
fn longest_operator_wins() {
    assert_eq!(value("2**3"), ratio(8, 1));
    assert_eq!(value("2 * 3"), ratio(6, 1));
    assert_eq!(
        to_postfix("2***3"),
        Err(GrammarError::UnexpectedToken {
            span: Span::new(3, 4),
            expected: "an operand",
        })
    );
}

#[test]
fn multiplication_binds_tighter_than_addition() {
    assert_eq!(value("2+3*4"), ratio(14, 1));
    assert_eq!(value("2*3^2"), ratio(18, 1));
    assert_eq!(value("(2+3)*4"), ratio(20, 1));
    assert_eq!(value("2+3-4+5"), ratio(6, 1));
    assert_eq!(value("8-3-2"), ratio(3, 1));
    assert_eq!(value("8/4/2"), ratio(1, 1));
    assert_eq!(value("6/2*3"), ratio(9, 1));
}

#[test]
fn arithmetic_stays_exact_through_the_grammar() {
    assert_eq!(textual("0.1 + 0.2"), "0.3");
    assert_eq!(textual("1/3*3"), "1");
    assert_eq!(textual("1/3"), "approx. 0.3333333333");
    assert_eq!(textual("1/8"), "0.125");
    assert_eq!(value("0.1 + 0.2"), ratio(3, 10));
    assert_eq!(value("-7/3"), ratio(-7, 3));
}

#[test]
fn unary_chains_are_iterative_prefixes() {
    assert_eq!(value("--1"), ratio(1, 1));
    assert_eq!(value("-----1"), ratio(-1, 1));
    assert_eq!(value("+-+1"), ratio(-1, 1));
    assert_eq!(value("+3"), ratio(3, 1));
    assert_eq!(value("1--1"), ratio(2, 1));
    assert_eq!(value("1+-1"), ratio(0, 1));
    assert_eq!(value("1 - - 1"), ratio(2, 1));
}

#[test]
fn number_literals_carry_fractions_and_scientific_suffixes() {
    assert_eq!(value(".5"), ratio(1, 2));
    assert_eq!(value("1e3"), ratio(1000, 1));
    assert_eq!(value("2e2"), ratio(200, 1));
    assert_eq!(value("1E-3"), ratio(1, 1000));
    assert_eq!(textual("1E-3"), "0.001");
}

#[test]
fn power_exponent_cap_is_inclusive() {
    assert_eq!(MAX_POWER_EXPONENT, 32);
    assert_eq!(value("2^32"), ratio(4_294_967_296, 1));
    assert_eq!(value("2^-32"), ratio(1, 4_294_967_296));
    assert_eq!(value("0^32"), ratio(0, 1));
    assert_eq!(value("1^32"), ratio(1, 1));
    assert_eq!(
        eval("2^33"),
        Err(GrammarError::ExponentOutOfRange {
            span: Span::new(1, 2),
            exponent: 33,
        })
    );
    assert_eq!(
        eval("2^-33"),
        Err(GrammarError::ExponentOutOfRange {
            span: Span::new(1, 2),
            exponent: -33,
        })
    );
    assert_eq!(
        eval("1^1000000"),
        Err(GrammarError::ExponentOutOfRange {
            span: Span::new(1, 2),
            exponent: 1_000_000,
        })
    );
}

#[test]
fn only_signed_integer_exponents_are_in_scope() {
    assert_eq!(
        eval("2^0.5"),
        Err(GrammarError::NonIntegerExponent {
            span: Span::new(1, 2),
            exponent: ratio(1, 2),
        })
    );
    assert_eq!(
        eval("4^(1/2)"),
        Err(GrammarError::NonIntegerExponent {
            span: Span::new(1, 2),
            exponent: ratio(1, 2),
        })
    );
}

#[test]
fn division_by_zero_is_reported_at_the_operator() {
    assert_eq!(
        eval("1/0"),
        Err(arithmetic(Span::new(1, 2), RationalError::DivideByZero))
    );
    assert_eq!(
        eval("0/0"),
        Err(arithmetic(Span::new(1, 2), RationalError::DivideByZero))
    );
    assert_eq!(
        eval("1/(2-2)"),
        Err(arithmetic(Span::new(1, 2), RationalError::DivideByZero))
    );
    assert_eq!(
        eval("0^-1"),
        Err(arithmetic(Span::new(1, 2), RationalError::DivideByZero))
    );
}

#[test]
fn exact_results_past_the_stored_cap_are_reported() {
    // 2^64 is about 1.8e19, above the 10^18 stored cap.
    assert_eq!(
        eval("2^32*2^32"),
        Err(arithmetic(Span::new(4, 5), RationalError::OutOfRange))
    );
}

#[test]
fn input_byte_cap_is_inclusive() {
    let at_cap = format!("1{}", " ".repeat(MAX_INPUT_BYTES - 1));
    assert_eq!(at_cap.len(), MAX_INPUT_BYTES);
    assert_eq!(evaluate(&at_cap), Ok(Rational::ONE));

    let over_cap = format!("1{}", " ".repeat(MAX_INPUT_BYTES));
    assert_eq!(over_cap.len(), MAX_INPUT_BYTES + 1);
    assert_eq!(
        tokenize(&over_cap),
        Err(GrammarError::InputTooLong {
            bytes: MAX_INPUT_BYTES + 1,
            limit: MAX_INPUT_BYTES,
        })
    );
}

#[test]
fn token_cap_is_inclusive() {
    let at_cap = format!("{}1", "-".repeat(MAX_TOKENS - 1));
    assert_eq!(tokenize(&at_cap).expect("1024 tokens").len(), MAX_TOKENS);
    assert_eq!(evaluate(&at_cap), Ok(ratio(-1, 1)));

    let over_cap = format!("{}1", "-".repeat(MAX_TOKENS));
    assert_eq!(
        tokenize(&over_cap),
        Err(GrammarError::TooManyTokens { limit: MAX_TOKENS })
    );
}

#[test]
fn power_chains_consume_the_token_budget_not_stack_depth() {
    // A power chain of n operands costs 2n - 1 tokens, so the longest chain
    // inside the budget is 512 ones and 511 carets.
    let links = MAX_TOKENS / 2 - 1;
    let at_cap = vec!["1"; links + 1].join("^");
    let tokens = tokenize(&at_cap).expect("1023 tokens");
    assert_eq!(tokens.len(), MAX_TOKENS - 1);
    let program = to_postfix(&at_cap).expect("power chain should compile");
    assert_eq!(program.len(), MAX_TOKENS - 1);
    assert_eq!(
        fend::eval_program(&program).map(|quantity| quantity.value()),
        Ok(Rational::ONE)
    );

    let over_cap = vec!["1"; links + 2].join("^");
    assert_eq!(
        tokenize(&over_cap),
        Err(GrammarError::TooManyTokens { limit: MAX_TOKENS })
    );
}

#[test]
fn prefixes_and_powers_mix_without_recursing_on_input_length() {
    // 511 prefixes, one number and 255 power links: 1022 tokens, 1022
    // instructions, and a result only the iterative stack reaches.
    let source = format!("{}1{}", "-".repeat(511), "^1".repeat(255));
    let program = to_postfix(&source).expect("mixed chain should compile");
    assert_eq!(program.len(), 1022);
    assert!(program.len() <= MAX_TOKENS);
    assert_eq!(
        fend::eval_program(&program).map(|quantity| quantity.value()),
        Ok(ratio(-1, 1))
    );
}

#[test]
fn nesting_cap_is_inclusive() {
    let wrap = |levels: usize| format!("{}1+1{}", "(".repeat(levels), ")".repeat(levels));
    assert_eq!(MAX_NESTING_DEPTH, 64);
    let at_cap = wrap(MAX_NESTING_DEPTH);
    assert_eq!(evaluate(&at_cap), Ok(ratio(2, 1)));
    assert_eq!(
        eval(&wrap(MAX_NESTING_DEPTH + 1)),
        Err(GrammarError::NestingTooDeep {
            limit: MAX_NESTING_DEPTH,
        })
    );
    // Nesting is a separate budget from the token count: the boundary input
    // uses 131 tokens.
    assert_eq!(tokenize(&at_cap).expect("nested input lexes").len(), 131);
}

#[test]
fn malformed_syntax_is_rejected() {
    let cases: &[(&str, GrammarError)] = &[
        ("", GrammarError::EmptyExpression),
        ("   ", GrammarError::EmptyExpression),
        (
            "1+",
            GrammarError::UnexpectedEnd {
                expected: "an operand",
            },
        ),
        (
            "2^",
            GrammarError::UnexpectedEnd {
                expected: "an operand",
            },
        ),
        (
            "*1",
            GrammarError::UnexpectedToken {
                span: Span::new(0, 1),
                expected: "an operand",
            },
        ),
        (
            "1 2",
            GrammarError::UnexpectedToken {
                span: Span::new(2, 3),
                expected: "an operator",
            },
        ),
        (
            "2(3)",
            GrammarError::UnexpectedToken {
                span: Span::new(1, 2),
                expected: "an operator",
            },
        ),
        (
            "()",
            GrammarError::UnexpectedToken {
                span: Span::new(1, 2),
                expected: "an operand",
            },
        ),
        (
            "1^^2",
            GrammarError::UnexpectedToken {
                span: Span::new(2, 3),
                expected: "an operand",
            },
        ),
        (
            "(1",
            GrammarError::UnclosedParenthesis {
                span: Span::new(0, 1),
            },
        ),
        (
            "1)",
            GrammarError::UnexpectedCloseParenthesis {
                span: Span::new(1, 2),
            },
        ),
        // A trailing point is a literal that never finished, not a number
        // followed by a name.
        (
            "1..2",
            GrammarError::InvalidNumber {
                span: Span::new(0, 2),
                error: ParseError::MissingDigits,
            },
        ),
        (
            "3.",
            GrammarError::InvalidNumber {
                span: Span::new(0, 2),
                error: ParseError::MissingDigits,
            },
        ),
        (
            "1e",
            GrammarError::InvalidNumber {
                span: Span::new(0, 2),
                error: ParseError::MalformedExponent,
            },
        ),
        (
            "1 @ 2",
            GrammarError::UnexpectedCharacter {
                at: 2,
                character: '@',
            },
        ),
        ("1 + ²", GrammarError::NonAsciiInput { at: 4 }),
    ];
    for (source, expected) in cases {
        assert_eq!(evaluate(source), Err(*expected), "input {source:?}");
    }
}

#[test]
fn names_are_resolved_against_the_admitted_units() {
    // The quantity stage resolves names, so a name is only rejected when it is
    // outside the admitted unit table.
    let tokens = tokenize("3 m^2").expect("names lex");
    assert_eq!(tokens.len(), 4);
    assert_eq!(tokens[1].kind, TokenKind::Ident);
    assert_eq!(tokens[1].span.text("3 m^2"), "m");
    assert_eq!(value("3 m^2"), ratio(3, 1));
    assert_eq!(
        eval("3 mile"),
        Err(GrammarError::UnknownUnit {
            span: Span::new(2, 6),
        })
    );
    // A name can never start with `e` after a literal's mantissa: that `e` opens
    // a scientific exponent, which has to be complete.
    assert_eq!(
        eval("1e"),
        Err(GrammarError::InvalidNumber {
            span: Span::new(0, 2),
            error: ParseError::MalformedExponent,
        })
    );
    assert_eq!(
        eval("pi"),
        Err(GrammarError::UnknownUnit {
            span: Span::new(0, 2),
        })
    );
    assert_eq!(
        eval("3 to km").map(|quantity| quantity.value()),
        Err(GrammarError::IncompatibleUnits {
            span: Span::new(2, 4),
        })
    );
}

#[test]
fn unrepresentable_literals_are_rejected_at_the_number() {
    let too_many_digits = "1".repeat(90);
    match eval(&too_many_digits) {
        Err(GrammarError::InvalidNumber { span, error }) => {
            assert_eq!(span, Span::new(0, 90));
            assert_eq!(error, ParseError::TooManySignificantDigits);
        }
        other => panic!("expected an invalid number, got {other:?}"),
    }

    match eval("1000000000000000000000") {
        Err(GrammarError::InvalidNumber { span, error }) => {
            assert_eq!(span, Span::new(0, 22));
            assert_eq!(error, ParseError::OutOfRange);
        }
        other => panic!("expected an out-of-range number, got {other:?}"),
    }
}

#[test]
fn token_spans_point_at_the_source_bytes() {
    let source = "1 + 22 ** 3";
    let tokens = tokenize(source).expect("input should lex");
    let shape: Vec<(TokenKind, Span)> = tokens.iter().map(|t| (t.kind, t.span)).collect();
    assert_eq!(
        shape,
        vec![
            (TokenKind::Number(Rational::ONE), Span::new(0, 1)),
            (TokenKind::Plus, Span::new(2, 3)),
            (TokenKind::Number(ratio(22, 1)), Span::new(4, 6)),
            (TokenKind::Caret, Span::new(7, 9)),
            (TokenKind::Number(ratio(3, 1)), Span::new(10, 11)),
        ]
    );
    for (_, span) in &shape {
        assert!(!span.is_empty());
        assert_eq!(span.len(), span.end - span.start);
        assert!(!span.text(source).is_empty());
    }
    assert_eq!(tokens[3].span.text(source), "**");
}

#[test]
fn complete_consumption_is_required() {
    for source in ["1 2", "1)", "1 1", "2 3 4"] {
        assert!(evaluate(source).is_err(), "{source:?} should not evaluate");
    }
    assert_eq!(evaluate(" 1 + 2 "), Ok(ratio(3, 1)));
}

#[test]
fn scalar_zero_to_the_zero_is_undefined() {
    // Zero to the power zero is refused with a typed error, as the comparator and
    // the pinned reference do, and the message is part of the surface.
    let undefined = GrammarError::Arithmetic {
        span: Span::new(1, 2),
        error: RationalError::ZeroToThePowerOfZero,
    };
    assert_eq!(eval("0^0"), Err(undefined));
    // `**` is one operator token, so its span covers both bytes.
    assert_eq!(
        eval("0**0"),
        Err(arithmetic(
            Span::new(1, 3),
            RationalError::ZeroToThePowerOfZero
        ))
    );
    assert_eq!(
        undefined.to_string(),
        "zero to the power of zero is undefined at offset 1"
    );
    // The base and the exponent are evaluated first, so any exact zero triggers
    // the same report at the operator that powered it.
    assert_eq!(
        eval("-0^0"),
        Err(arithmetic(
            Span::new(2, 3),
            RationalError::ZeroToThePowerOfZero
        ))
    );
    assert_eq!(
        eval("0.0^0"),
        Err(arithmetic(
            Span::new(3, 4),
            RationalError::ZeroToThePowerOfZero
        ))
    );
    assert_eq!(
        eval("(1-1)^0"),
        Err(arithmetic(
            Span::new(5, 6),
            RationalError::ZeroToThePowerOfZero
        ))
    );
}

#[test]
fn zero_keeps_its_positive_powers_and_nonzero_bases_keep_exponent_zero() {
    assert_eq!(value("0^1"), ratio(0, 1));
    assert_eq!(value("0^2"), ratio(0, 1));
    assert_eq!(value("0^32"), ratio(0, 1));
    assert_eq!(textual("0^2"), "0");
    assert_eq!(value("2^0"), ratio(1, 1));
    assert_eq!(value("1^0"), ratio(1, 1));
    assert_eq!(value("(-3)^0"), ratio(1, 1));
    assert_eq!(value("0.5^0"), ratio(1, 1));
    assert_eq!(evaluate("1-1^0"), Ok(ratio(0, 1)));
    // Zero to a negative power stays a division by zero, reported at the `^`.
    assert_eq!(
        eval("0^-1"),
        Err(arithmetic(Span::new(1, 2), RationalError::DivideByZero))
    );
    assert_eq!(
        eval("0^-32"),
        Err(arithmetic(Span::new(1, 2), RationalError::DivideByZero))
    );
}

#[test]
fn a_fraction_selector_renders_the_reduced_fraction() {
    // The whole result is rendered as a reduced fraction, and the amount itself
    // is untouched: only the number format changes. A unit suffix multiplies at
    // the `*` and `/` level, so `1/3 kg` is already one third of a kilogram and
    // the parenthesised spelling is the same amount.
    assert_eq!(display("1/3 kg to fraction"), "1/3 kg");
    assert_eq!(display("1/3 kg"), "approx. 0.3333333333 kg");
    assert_eq!(display("(1/3) kg to fraction"), "1/3 kg");
    assert_eq!(display("(1/3) kg"), "approx. 0.3333333333 kg");
    // All three connector spellings select the same rendering.
    assert_eq!(display("1/3 to fraction"), "1/3");
    assert_eq!(display("1/3 as fraction"), "1/3");
    assert_eq!(display("1/3 in fraction"), "1/3");
    assert_eq!(display("1/3"), "approx. 0.3333333333");
    // A terminating decimal is replaced too, so the selector is not a fallback.
    assert_eq!(display("1/8"), "0.125");
    assert_eq!(display("1/8 to fraction"), "1/8");
    // Reduced, signed, whole and compound values.
    assert_eq!(display("2/4 to fraction"), "1/2");
    assert_eq!(display("-7/3 to fraction"), "-7/3");
    assert_eq!(display("6/3 to fraction"), "2");
    assert_eq!(display("3/2 + 1/6 to fraction"), "5/3");
    // The suffix chains at the `*` and `/` level, so `1 m / 3 s` is
    // `(1 m / 3) * s` and takes `s` rather than `s^-1`.
    assert_eq!(display("1 m / 3 s to fraction"), "1/3 m s");
    assert_eq!(display("1 m / (3 s) to fraction"), "1/3 m / s");
    // A parenthesised operand may be selected as a whole, which is not the same
    // as selecting a fraction inside the parentheses.
    assert_eq!(display("(7/3) to fraction"), "7/3");
    // Selection after a unit conversion renders the converted result.
    assert_eq!(display("1 ft to m to fraction"), "381/1250 m");
    assert_eq!(display("1 m to cm to fraction"), "100 cm");
    assert_eq!(display("1 m/s to km/h to fraction"), "18/5 km / h");
    // The evaluated quantity is the same with and without the selector.
    assert_eq!(eval("1 m to cm to fraction"), eval("1 m to cm"));
    // The selector is a converter target, so a chain may convert after it: the
    // rendering applies to the result of the conversions that follow.
    assert_eq!(display("1/3 m to fraction to cm"), "100/3 cm");
    assert_eq!(display("1/3 m to cm to fraction"), "100/3 cm");
    assert_eq!(display("1 m to fraction to cm to mm"), "1000 mm");
}

#[test]
fn a_fraction_selector_is_a_bare_converter_target() {
    // Only the bare name selects: used as a product, a quotient or a powered
    // factor it is an unknown identifier, because `fraction` is not a unit.
    for (source, span) in [
        ("1/3 kg to fraction + 1", Span::new(10, 18)),
        ("1/3 kg to fraction * 2", Span::new(10, 18)),
        ("1/3 kg to fraction / 2", Span::new(10, 18)),
        ("1/3 kg to fraction^2", Span::new(10, 18)),
        ("1/3 kg to 2 fraction", Span::new(12, 20)),
    ] {
        assert_eq!(
            eval(source),
            Err(GrammarError::UnknownUnit { span }),
            "input {source:?}"
        );
    }
    // The connector still needs something to select on.
    assert_eq!(
        eval("to fraction"),
        Err(GrammarError::UnexpectedToken {
            span: Span::new(0, 2),
            expected: "an operand",
        })
    );
    // `fraction` is not an admitted unit, so elsewhere it is an unknown name.
    assert_eq!(
        eval("fraction"),
        Err(GrammarError::UnknownUnit {
            span: Span::new(0, 8),
        })
    );
    assert_eq!(
        eval("1 m fraction"),
        Err(GrammarError::UnknownUnit {
            span: Span::new(4, 12),
        })
    );
}
