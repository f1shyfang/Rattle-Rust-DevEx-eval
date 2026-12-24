//! End-to-end checks for the quantity stage, through the crate's public API.
//!
//! Every observation the brief records appears here: the foot is `381/1250` m,
//! the inch is `127/5000` m, `inch` and `inches` resolve and render as the full
//! name `inch` at a coefficient of exactly one and `inches` otherwise, this
//! candidate also admits the `in` symbol where a reference only sees the
//! connector and converts when a target follows a quantity that already carries a
//! unit (`1 m in in` is inches), `+` and `-` measure their right operand in the
//! left display unit so `1 m + 1 cm` is `1.01 m`, the zero exception covers a zero
//! right operand of `+` and `-` only, and an explicit zero conversion target is
//! still dimension-checked. The three named examples are pinned as well:
//! `1 m/s to km/h` is `3.6 km / h`, `1 m^2 to cm^2` is `10000 cm^2` and `1m/cm` is
//! `100`. An explicit target is displayed from the factors it wrote, so
//! `1 m^2 to cm*cm` is `10000 cm cm` and `1 m to cm^0*m` is `1 cm^0 m`, while its
//! unit and dimension stay the canonical ones.

use fend::{
    eval, format_quantity, GrammarError, Quantity, Rational, RationalError, Span,
    MAX_POWER_EXPONENT, MAX_UNIT_EXPONENT,
};

fn quantity(text: &str) -> Quantity {
    eval(text).unwrap_or_else(|error| panic!("{text:?} should evaluate, got {error}"))
}

fn textual(text: &str) -> String {
    format_quantity(&quantity(text))
}

/// Evaluate and render through the grammar's own display entry point, which also
/// honours a `to fraction` / `as fraction` / `in fraction` selector.
fn display(text: &str) -> String {
    fend::eval_display(text).unwrap_or_else(|error| panic!("{text:?} should render, got {error}"))
}

fn failure(text: &str) -> GrammarError {
    match eval(text) {
        Ok(value) => panic!(
            "{text:?} should not evaluate, got {}",
            format_quantity(&value)
        ),
        Err(error) => error,
    }
}

fn ratio(numerator: i128, denominator: i128) -> Rational {
    Rational::new(numerator, denominator).expect("value should be representable")
}

fn arithmetic(span: Span, error: RationalError) -> GrammarError {
    GrammarError::Arithmetic { span, error }
}

#[test]
fn historical_foot_and_inch_factors_are_exact() {
    // ft = 381/1250 m = 0.3048 m and in = 127/5000 m = 0.0254 m, both exact.
    assert_eq!(quantity("1 ft").unit().scale(), Ok(ratio(381, 1250)));
    assert_eq!(quantity("1 in").unit().scale(), Ok(ratio(127, 5000)));
    assert_eq!(textual("1 ft to m"), "0.3048 m");
    assert_eq!(textual("1 in to m"), "0.0254 m");
    // Twelve inches are one foot, and a foot is 30.48 cm: the conversion is
    // exact in both directions. The inch renders its full name, and the
    // coefficient decides between the singular and the plural.
    assert_eq!(textual("1 ft to in"), "12 inches");
    assert_eq!(textual("12 inches to ft"), "1 ft");
    assert_eq!(textual("1 ft to cm"), "30.48 cm");
    assert_eq!(textual("1 in to cm"), "2.54 cm");
    // 6.4516 cm^2 and 16.387064 cm^3 are the exact squares and cubes of 2.54 cm.
    assert_eq!(textual("1 in^2 to cm^2"), "6.4516 cm^2");
    assert_eq!(textual("1 in^3 to cm^3"), "16.387064 cm^3");
    // 1250/381 has no terminating decimal, so the stage-one formatter's ten-place
    // approximation shows through unchanged.
    assert_eq!(textual("1 m to ft"), "approx. 3.2808398950 ft");
    // The target keeps the spelling it asked for, so `feet` stays `feet`; only
    // the inch has a written-out form and a singular, which agrees with the
    // coefficient.
    assert_eq!(textual("1 metre to feet"), "approx. 3.2808398950 feet");
}

#[test]
fn admitted_spellings_resolve_to_the_canonical_symbol() {
    let groups: &[(&str, &[&str])] = &[
        ("m", &["m", "meter", "meters", "metre", "metres"]),
        (
            "cm",
            &[
                "cm",
                "centimeter",
                "centimeters",
                "centimetre",
                "centimetres",
            ],
        ),
        (
            "km",
            &["km", "kilometer", "kilometers", "kilometre", "kilometres"],
        ),
        (
            "mm",
            &[
                "mm",
                "millimeter",
                "millimeters",
                "millimetre",
                "millimetres",
            ],
        ),
        ("in", &["in", "inch", "inches"]),
        ("ft", &["ft", "foot", "feet"]),
        ("g", &["g", "gram", "grams", "gramme", "grammes"]),
        (
            "kg",
            &["kg", "kilogram", "kilograms", "kilogramme", "kilogrammes"],
        ),
        ("s", &["s", "sec", "secs", "second", "seconds"]),
        ("min", &["min", "mins", "minute", "minutes"]),
        ("h", &["h", "hr", "hrs", "hour", "hours"]),
    ];
    // Every unit but the inch displays its canonical symbol, whatever spelling
    // it was written with; the inch is written out instead, and agrees with the
    // coefficient.
    for (symbol, spellings) in groups {
        let shown = if *symbol == "in" { "inch" } else { symbol };
        for spelling in *spellings {
            assert_eq!(
                textual(&format!("1 {spelling}")),
                format!("1 {shown}"),
                "spelling {spelling:?} should display as {shown:?}"
            );
        }
    }
    // A coefficient survives any spelling, and plurals are ordinary names.
    assert_eq!(textual("3 feet"), "3 ft");
    assert_eq!(textual("2 inches"), "2 inches");
    assert_eq!(textual("2 kilograms"), "2 kg");
    assert_eq!(textual("5 minutes"), "5 min");
    assert_eq!(textual("2 hours"), "2 h");
    // Scale factors stay exact for every admitted unit.
    assert_eq!(quantity("1 cm").unit().scale(), Ok(ratio(1, 100)));
    assert_eq!(quantity("1 mm").unit().scale(), Ok(ratio(1, 1000)));
    assert_eq!(quantity("1 km").unit().scale(), Ok(ratio(1000, 1)));
    assert_eq!(quantity("1 kg").unit().scale(), Ok(ratio(1000, 1)));
    assert_eq!(quantity("1 min").unit().scale(), Ok(ratio(60, 1)));
    assert_eq!(quantity("1 h").unit().scale(), Ok(ratio(3600, 1)));
}

#[test]
fn the_inch_symbol_coexists_with_the_in_connector() {
    // Before an operand `in` is the inch, which is what this candidate adds.
    assert_eq!(textual("1 in"), "1 inch");
    assert_eq!(textual("1 inch"), "1 inch");
    assert_eq!(textual("1 in to cm"), "2.54 cm");
    // Between a complete quantity and a target it is the connector.
    assert_eq!(textual("1 m in cm"), "100 cm");
    assert_eq!(textual("1 m/s in km/h"), "3.6 km / h");
    // A quantity that already carries a unit converts even when the target is
    // the inch itself, because the converter reading is the stronger one.
    assert_eq!(textual("1 m in in"), "approx. 39.3700787402 inches");
    assert_eq!(textual("1 ft in in"), "12 inches");
    // The singular is reserved for a coefficient of exactly one.
    assert_eq!(textual("1 inch to in"), "1 inch");
    assert_eq!(textual("0.0254 m to in"), "1 inch");
    assert_eq!(textual("2 in"), "2 inches");
    assert_eq!(textual("-1 in"), "-1 inches");
    assert_eq!(textual("0 in"), "0 inches");
    // Both readings at once: the last candidate converts, the earlier one is a
    // unit, so this is an inch converted to centimetres, not a dimensionless 1
    // converted to inch-centimetres.
    assert_eq!(textual("1 in in cm"), "2.54 cm");
    assert_eq!(textual("2 in in cm"), "5.08 cm");
    // `as` is the other hard connector.
    assert_eq!(textual("1 m as cm"), "100 cm");
    // A trailing `in` after a quantity that already has a unit can only be the
    // connector, so it is an incomplete conversion rather than an inch factor.
    assert_eq!(
        failure("1 m in"),
        GrammarError::UnexpectedEnd {
            expected: "a conversion target",
        }
    );
    assert_eq!(
        failure("1 in in"),
        GrammarError::UnexpectedEnd {
            expected: "a conversion target",
        }
    );
    // A number before `in` leaves it the inch, so inch operands keep working.
    assert_eq!(textual("1 in"), "1 inch");
    assert_eq!(textual("2 * 1 in"), "2 inches");
    // A leading `in` followed by a target does convert, and the source is the
    // dimensionless 1, so the dimensions do not match.
    assert_eq!(
        failure("1 in cm"),
        GrammarError::IncompatibleUnits {
            span: Span::new(2, 4),
        }
    );
}

#[test]
fn conversion_targets_may_be_products_quotients_and_powers() {
    assert_eq!(textual("1 m/s to km/h"), "3.6 km / h");
    assert_eq!(textual("1 km/h to m/s"), "approx. 0.2777777778 m / s");
    assert_eq!(textual("1 m/s to m/min"), "60 m / min");
    assert_eq!(textual("1 m^2 to cm^2"), "10000 cm^2");
    assert_eq!(textual("1 m*m to cm^2"), "10000 cm^2");
    assert_eq!(textual("1 m/s^2 to km/h^2"), "12960 km / h^2");
    assert_eq!(textual("1 m^3 to cm^3"), "1000000 cm^3");
    assert_eq!(textual("1 m^2 to m^2"), "1 m^2");
    assert_eq!(textual("1 m/s to m/s"), "1 m / s");
    // Products and quotients of a quantity target: the target may carry its own
    // coefficient.
    assert_eq!(textual("1 m to 2 cm"), "50 cm");
    assert_eq!(textual("1 to 2"), "0.5");
    // Masses and times use the same exact machinery.
    assert_eq!(textual("1 kg to g"), "1000 g");
    assert_eq!(textual("1 g to kg"), "0.001 kg");
    assert_eq!(textual("5 km to m"), "5000 m");
    assert_eq!(textual("1.5 km to m"), "1500 m");
    assert_eq!(textual("100 cm to m"), "1 m");
    assert_eq!(textual("60 s to min"), "1 min");
    assert_eq!(textual("1 h to min"), "60 min");
    assert_eq!(textual("1 h to s"), "3600 s");
    assert_eq!(textual("2 min to s"), "120 s");
    assert_eq!(textual("1 s to min"), "approx. 0.0166666667 min");
    // Addition converts its right operand too, so a mixed sum needs no explicit
    // conversion; the conversion is still what decides the display unit.
    assert_eq!(textual("2 h + 30 min"), "2.5 h");
    assert_eq!(textual("2 h to min"), "120 min");
}

#[test]
fn an_explicit_target_keeps_the_factors_it_wrote() {
    // The written factors are display state, apart from the calculation: the
    // converted quantity carries the canonical unit of the target (so the scale
    // factor and the dimension are the ones `cm^2` has) and displays the two
    // factors as they were written.
    let squared = quantity("1 m^2 to cm*cm");
    assert_eq!(squared.value(), ratio(10_000, 1));
    assert_eq!(squared.unit().scale(), Ok(ratio(1, 10_000)));
    assert_eq!(textual("1 m^2 to cm*cm"), "10000 cm cm");
    assert_eq!(display("1 m^2 to cm*cm"), "10000 cm cm");
    // Repeats stay repeated, and a coefficient of one does not merge them.
    assert_eq!(textual("1 m^2 to m*m"), "1 m m");
    assert_eq!(display("1 m^2 to m*m"), "1 m m");
    // A pair that cancels is kept as a pair, and the dimension it cancels to is
    // the canonical `unitless`.
    assert_eq!(textual("1 to h/h"), "1 h / h");
    assert_eq!(quantity("1 to h/h").value(), ratio(1, 1));
    assert!(quantity("1 to h/h").is_dimensionless());
    // The `/` scopes decide the sign of a factor, including inside a group.
    assert_eq!(textual("1 m/s to m/s"), "1 m / s");
    assert_eq!(textual("1 m/s to m*s/(s*s)"), "1 m s / s s");
    assert_eq!(textual("1 m/s to (m/s)"), "1 m / s");
    // A requested alias is kept, so the target's own spelling is displayed.
    assert_eq!(textual("2 h to hrs"), "2 hrs");
    assert_eq!(textual("1 m to centimeter"), "100 centimeter");
    // A factor written at exponent zero is part of the requested display.
    assert_eq!(textual("1 m to cm^0*m"), "1 cm^0 m");
    // Ordinary results are untouched: only an explicit target overrides the
    // canonical text.
    assert_eq!(textual("1 m/m"), "1");
    assert_eq!(textual("1 m * 1 s"), "1 m s");
    assert_eq!(textual("1 m/s"), "1 m / s");
    assert_eq!(textual("1 m^2"), "1 m^2");
    assert_eq!(textual("1 m to cm"), "100 cm");
}

#[test]
fn dimensional_cancellation_comes_out_as_a_plain_number() {
    assert_eq!(textual("1m/cm"), "100");
    assert_eq!(textual("1 km/mm"), "1000000");
    assert_eq!(textual("1 mm/m"), "0.001");
    assert_eq!(textual("1 m/m"), "1");
    assert_eq!(textual("1 km^6 / m^6"), "1000000000000000000");
    assert_eq!(textual("1 m^32 / m^32"), "1");
    assert!(quantity("1m/cm").is_dimensionless());
    assert!(quantity("1m/cm").unit().is_empty());
    // A coefficient on the cancelled side scales the plain number: half a metre
    // per centimetre is 50.
    assert_eq!(textual("0.5 m/cm"), "50");
}

#[test]
fn unit_suffixes_bind_to_the_unit_and_implicit_arithmetic_is_documented() {
    // An exponent written after a unit belongs to the unit factor, bracketed or
    // not, because `^` binds tighter than the implicit multiplication; a group is
    // what squares the whole term.
    assert_eq!(textual("3 m^2"), "3 m^2");
    assert_eq!(textual("3 m^(2)"), "3 m^2");
    assert_eq!(textual("(3 m)^2"), "9 m^2");
    assert_eq!(textual("2 m^(2)"), "2 m^2");
    assert_eq!(textual("2 m^2"), "2 m^2");
    // A unit suffix is the third operator of the `*` and `/` level: it applies
    // after a pending scalar power and then chains left-associatively, so a
    // quotient keeps its coefficient and the unit after it multiplies.
    assert_eq!(textual("1/3 kg"), "approx. 0.3333333333 kg");
    assert_eq!(textual("2/3kg"), "approx. 0.6666666667 kg");
    assert_eq!(textual("8/2 m^2"), "4 m^2");
    assert_eq!(textual("2^-3 m"), "0.125 m");
    // Written forms of implicit arithmetic, and the reading they now share: the
    // suffix multiplies, so `1m/1s` is the chained product `1 m s` while
    // `1m/(1s)` is the explicit metre per second.
    assert_eq!(textual("1m/1s"), "1 m s");
    assert_eq!(textual("1m/(1s)"), "1 m / s");
    assert_eq!(textual("1m/s"), "1 m / s");
    assert_eq!(textual("1/1s"), "1 s");
    assert_eq!(textual("1/1m"), "1 m");
    // An explicit group decides on its own, which is how the inverse unit is
    // written.
    assert_eq!(textual("1/(3kg)"), "approx. 0.3333333333 kg^-1");
    assert_eq!(textual("1/(1m)"), "1 m^-1");
    assert_eq!(textual("6 m / 2 s"), "3 m s");
    assert_eq!(textual("6 m / (2 s)"), "3 m / s");
    assert_eq!(textual("6 m / 2"), "3 m");
    assert_eq!(textual("2 m * 3 s"), "6 m s");
    assert_eq!(textual("1 m * 1 m"), "1 m^2");
    assert_eq!(textual("1 m^2/m"), "1 m");
    // Same-dimension units are not merged, which is what keeps the written form.
    assert_eq!(textual("1 m * cm"), "1 m cm");
    assert_eq!(textual("1 kg m / s^2"), "1 m kg / s^2");
    assert_eq!(textual("9.81 m/s^2"), "9.81 m / s^2");
    assert_eq!(textual("-1 m"), "-1 m");
    assert_eq!(textual("-(1 m)"), "-1 m");
    assert_eq!(textual("(1 m)"), "1 m");
    assert_eq!(textual("1 m^0"), "1");
    assert_eq!(textual("1 m - 2 m"), "-1 m");
}

#[test]
fn addition_and_subtraction_measure_the_right_operand_in_the_left_unit() {
    assert_eq!(textual("1 m + 1 m"), "2 m");
    assert_eq!(textual("3 m + 2 m"), "5 m");
    assert_eq!(textual("1 km + 1 km"), "2 km");
    assert_eq!(textual("1 m - 1 m"), "0 m");
    assert_eq!(textual("1 in + 1 in"), "2 inches");
    assert_eq!(textual("1 m^2 + 1 m^2"), "2 m^2");
    // Same dimension, different units: the right operand is converted exactly
    // into the left display unit, which is what the result keeps.
    assert_eq!(textual("1 m + 1 cm"), "1.01 m");
    assert_eq!(textual("1 cm + 1 m"), "101 cm");
    assert_eq!(textual("1 km + 1 m"), "1.001 km");
    assert_eq!(textual("1 m + 1 km"), "1001 m");
    assert_eq!(textual("1 m - 1 cm"), "0.99 m");
    assert_eq!(textual("1 ft + 1 in"), "approx. 1.0833333333 ft");
    assert_eq!(display("1 ft + 1 in to fraction"), "13/12 ft");
    assert_eq!(textual("1 m^2 + 1 cm^2"), "1.0001 m^2");
    // Compound units convert the same way.
    assert_eq!(textual("1 m/s + 1 km/h"), "approx. 1.2777777778 m / s");
    assert_eq!(textual("2 h + 30 min"), "2.5 h");
    assert_eq!(textual("2 h - 30 min"), "1.5 h");
    // A different dimension has no common unit to convert into.
    assert_eq!(
        failure("1 m + 1 s"),
        GrammarError::IncompatibleUnits {
            span: Span::new(4, 5),
        }
    );
}

#[test]
fn first_addend_display_is_retained() {
    assert_eq!(textual("1 m + 2 m"), "3 m");
    assert_eq!(textual("1 km + 1 km"), "2 km");
    // A zero right operand keeps the left display, which is the only place the
    // rule is observable apart from plain same-unit arithmetic.
    assert_eq!(textual("1 in + 0"), "1 inch");
    assert_eq!(textual("1 km - 0"), "1 km");
    // A conversion keeps the target's display instead.
    assert_eq!(textual("1 m to cm"), "100 cm");
    assert_eq!(textual("100 cm to m"), "1 m");
}

#[test]
fn the_zero_exception_is_a_zero_right_operand_of_plus_and_minus() {
    assert_eq!(textual("1 m + 0"), "1 m");
    assert_eq!(textual("1 m - 0"), "1 m");
    // The rule looks at the right operand's value, not at its unit.
    assert_eq!(textual("1 m + 0 s"), "1 m");
    assert_eq!(textual("1 m - 0 s"), "1 m");
    assert_eq!(textual("1 m - 0 km"), "1 m");
    assert_eq!(textual("1 + 0 m"), "1");
    assert_eq!(textual("0 - 0 m"), "0");
    assert_eq!(textual("0 m + 0 s"), "0 m");
    // The same zero on the left is not exempt, in either order.
    assert_eq!(
        failure("0 + 1 m"),
        GrammarError::IncompatibleUnits {
            span: Span::new(2, 3),
        }
    );
    assert_eq!(
        failure("0 - 1 m"),
        GrammarError::IncompatibleUnits {
            span: Span::new(2, 3),
        }
    );
    // A non-zero right operand is not exempt either.
    assert_eq!(
        failure("2 m + 3"),
        GrammarError::IncompatibleUnits {
            span: Span::new(4, 5),
        }
    );
    // Multiplication and division are plain arithmetic, not the exception.
    assert_eq!(textual("1 m * 0"), "0 m");
    // And a conversion target is never absorbed.
    assert_eq!(textual("1 m to cm + 0"), "100 cm");
}

#[test]
fn incompatible_dimensions_are_reported_at_the_operator() {
    // Only a different dimension is incompatible now: a same-dimension operand
    // is measured in the left unit instead.
    assert_eq!(
        failure("1 m + 1 s"),
        GrammarError::IncompatibleUnits {
            span: Span::new(4, 5),
        }
    );
    assert_eq!(
        failure("1 kg + 1 m"),
        GrammarError::IncompatibleUnits {
            span: Span::new(5, 6),
        }
    );
    assert_eq!(
        failure("2 m + 3 s"),
        GrammarError::IncompatibleUnits {
            span: Span::new(4, 5),
        }
    );
    assert_eq!(
        failure("1 m^2 + 1 m"),
        GrammarError::IncompatibleUnits {
            span: Span::new(6, 7),
        }
    );
    assert_eq!(
        failure("1 m/s + 1 h"),
        GrammarError::IncompatibleUnits {
            span: Span::new(6, 7),
        }
    );
    // The same dimension is a conversion, in either order.
    assert_eq!(textual("1 m + 100 cm"), "2 m");
    assert_eq!(textual("100 cm + 1 m"), "200 cm");
    assert_eq!(textual("1 kg + 1 g"), "1.001 kg");
    assert_eq!(textual("1 ft + 1 in"), "approx. 1.0833333333 ft");
}

#[test]
fn explicit_zero_targets_are_still_dimension_checked() {
    // A plain `0` is dimensionless, so the dimensions are checked and fail
    // before the division could report zero.
    assert_eq!(
        failure("1 m to 0"),
        GrammarError::IncompatibleUnits {
            span: Span::new(4, 6),
        }
    );
    assert_eq!(
        failure("0 to m"),
        GrammarError::IncompatibleUnits {
            span: Span::new(2, 4),
        }
    );
    assert_eq!(
        failure("1 m to 0 s"),
        GrammarError::IncompatibleUnits {
            span: Span::new(4, 6),
        }
    );
    // With matching dimensions the zero target is a division by zero.
    assert_eq!(
        failure("1 m to 0 m"),
        arithmetic(Span::new(4, 6), RationalError::DivideByZero)
    );
    // A zero coefficient converts normally.
    assert_eq!(textual("0 m to cm"), "0 cm");
    assert_eq!(textual("-0 m"), "0 m");
    assert_eq!(textual("0 m"), "0 m");
}

#[test]
fn unit_exponents_and_scale_factors_are_bounded() {
    assert_eq!(MAX_UNIT_EXPONENT, MAX_POWER_EXPONENT as i32);
    assert_eq!(textual("1 m^32"), "1 m^32");
    assert_eq!(
        failure("1 m^33"),
        GrammarError::ExponentOutOfRange {
            span: Span::new(3, 4),
            exponent: 33,
        }
    );
    // The per-unit cap is checked when exponents combine, at the operator. In
    // `1 m^32 * 1 m` the combination happens at the implicit suffix
    // multiplication, whose span is the unit name, because the explicit `*`
    // joins `1 m^32` and the plain `1` first; a grouped operand moves the
    // failure back to the `*`.
    assert_eq!(
        failure("1 m^32 * 1 m"),
        GrammarError::UnitExponentOutOfRange {
            span: Span::new(11, 12),
        }
    );
    assert_eq!(
        failure("(1 m^32) * (1 m)"),
        GrammarError::UnitExponentOutOfRange {
            span: Span::new(9, 10),
        }
    );
    // Scale factors are exact where they fit and reported where they do not:
    // 10^-18 m^6 and 10^18 m^6 are inside the stored bounds, 10^-21 and 10^21
    // are not.
    assert_eq!(textual("1 mm^6"), "1 mm^6");
    assert_eq!(textual("1 mm^6 to m^6"), "0.000000000000000001 m^6");
    assert_eq!(textual("1 m^6 to km^6"), "0.000000000000000001 km^6");
    assert_eq!(textual("1 m^6 to mm^6"), "1000000000000000000 mm^6");
    assert_eq!(
        failure("1 m^7 to mm^7"),
        arithmetic(Span::new(6, 8), RationalError::OutOfRange)
    );
    assert_eq!(
        failure("1 mm^7 to m^7"),
        arithmetic(Span::new(7, 9), RationalError::OutOfRange)
    );
    assert_eq!(
        failure("1 km^7 to m^7"),
        arithmetic(Span::new(7, 9), RationalError::OutOfRange)
    );
    assert_eq!(
        failure("1 km^6 / mm^6"),
        arithmetic(Span::new(7, 8), RationalError::OutOfRange)
    );
    assert_eq!(
        failure("1 m^31 to cm^31"),
        arithmetic(Span::new(7, 9), RationalError::OutOfRange)
    );
}

#[test]
fn powers_need_a_plain_whole_exponent() {
    assert_eq!(
        failure("2^(1 m)"),
        GrammarError::ExponentWithUnit {
            span: Span::new(1, 2),
        }
    );
    assert_eq!(
        failure("2 m^0.5"),
        GrammarError::NonIntegerExponent {
            span: Span::new(3, 4),
            exponent: ratio(1, 2),
        }
    );
}

#[test]
fn names_outside_the_admitted_table_are_rejected_at_the_name() {
    assert_eq!(
        failure("1 mile"),
        GrammarError::UnknownUnit {
            span: Span::new(2, 6),
        }
    );
    assert_eq!(
        failure("pi"),
        GrammarError::UnknownUnit {
            span: Span::new(0, 2),
        }
    );
    // `1e` is not a number followed by the name `e`: an `e` after a mantissa
    // opens a scientific exponent, so the literal is incomplete.
    assert_eq!(
        failure("1e"),
        GrammarError::InvalidNumber {
            span: Span::new(0, 2),
            error: fend::ParseError::MalformedExponent,
        }
    );
    // Names are matched exactly, so case matters.
    assert_eq!(
        failure("1 Km"),
        GrammarError::UnknownUnit {
            span: Span::new(2, 4),
        }
    );
    // Temperature and currency are outside this stage's catalogue.
    assert_eq!(
        failure("1 celsius"),
        GrammarError::UnknownUnit {
            span: Span::new(2, 9),
        }
    );
    assert_eq!(
        failure("1 usd"),
        GrammarError::UnknownUnit {
            span: Span::new(2, 5),
        }
    );
    // The target side resolves names the same way.
    assert_eq!(
        failure("1 m^2 to mile"),
        GrammarError::UnknownUnit {
            span: Span::new(9, 13),
        }
    );
}

#[test]
fn division_by_zero_survives_the_unit_layer() {
    assert_eq!(
        failure("1 m / 0"),
        arithmetic(Span::new(4, 5), RationalError::DivideByZero)
    );
    assert_eq!(
        failure("1 m / (0 m)"),
        arithmetic(Span::new(4, 5), RationalError::DivideByZero)
    );
}

#[test]
fn the_quantity_keeps_the_coefficient_and_the_unit_apart() {
    let speed = quantity("1 m/s");
    assert_eq!(speed.value(), ratio(1, 1));
    assert_eq!(speed.unit().to_string(), "m / s");
    assert_eq!(speed.unit().dimension().exponent(0), Some(1));
    assert_eq!(speed.unit().dimension().exponent(1), Some(0));
    assert_eq!(speed.unit().dimension().exponent(2), Some(-1));
    assert!(!speed.is_dimensionless());
    let mass = quantity("2 kg");
    assert_eq!(mass.value(), ratio(2, 1));
    assert_eq!(mass.unit().dimension().exponent(1), Some(1));
    assert_eq!(mass.unit().scale(), Ok(ratio(1000, 1)));
}

#[test]
fn a_fraction_selector_keeps_the_display_unit() {
    // One third of a kilogram: the exact amount stays exact and the display unit
    // is retained, so only the number's rendering changes. A unit suffix
    // multiplies at the `*` and `/` level, so `1/3 kg` is one third of a
    // kilogram already and `(1/3) kg` is the same amount.
    assert_eq!(display("1/3 kg to fraction"), "1/3 kg");
    assert_eq!(textual("1/3 kg"), "approx. 0.3333333333 kg");
    assert_eq!(display("(1/3) kg to fraction"), "1/3 kg");
    assert_eq!(textual("(1/3) kg"), "approx. 0.3333333333 kg");
    // All three connector spellings select the same rendering.
    assert_eq!(display("(1/3) kg as fraction"), "1/3 kg");
    assert_eq!(display("(1/3) kg in fraction"), "1/3 kg");
    // Scaled, signed and compound units keep their canonical text.
    assert_eq!(display("(500/3) g to fraction"), "500/3 g");
    assert_eq!(display("(-2/3) m to fraction"), "-2/3 m");
    // The suffix chains at the `*` and `/` level, so this is `(1 m / 3) * s`.
    assert_eq!(display("1 m / 3 s to fraction"), "1/3 m s");
    assert_eq!(display("1 m / (3 s) to fraction"), "1/3 m / s");
    assert_eq!(display("(1/3) kg^2 to fraction"), "1/3 kg^2");
    // One third *per* kilogram needs the explicit group, and the selector
    // renders that quantity without changing it.
    assert_eq!(display("1/(3kg) to fraction"), "1/3 kg^-1");
    assert_eq!(textual("1/(3kg)"), "approx. 0.3333333333 kg^-1");
    // After a conversion the selector formats the converted result.
    assert_eq!(display("1 in to cm to fraction"), "127/50 cm");
    assert_eq!(display("1 m^2 to cm^2 to fraction"), "10000 cm^2");
    assert_eq!(display("1 m/s to km/h to fraction"), "18/5 km / h");
    // The selector is a converter target, so it may sit anywhere in a chain: the
    // rendering applies to the value the conversions produce.
    assert_eq!(display("1/3 m to fraction to cm"), "100/3 cm");
    assert_eq!(display("1 in to fraction to cm to mm"), "127/5 mm");
    // It renders only: no conversion, no rescaling and no re-unit.
    assert_eq!(quantity("(1/3) kg to fraction"), quantity("(1/3) kg"));
    assert_eq!(quantity("1 in to cm to fraction"), quantity("1 in to cm"));
    assert_eq!(quantity("1 in to cm to fraction").unit().to_string(), "cm");
}

#[test]
fn unit_suffixes_still_power_to_zero() {
    // A zero exponent on a unit suffix powers the unit factor, whose coefficient
    // is one, so the suffix algebra is untouched by the scalar `0^0` refusal.
    assert_eq!(textual("1 m^0"), "1");
    assert_eq!(textual("3 m^0"), "3");
    assert_eq!(textual("1 ft^0"), "1");
    assert_eq!(textual("1 kg^0 m"), "1 m");
    assert_eq!(textual("0 m^0"), "0");
    // A scalar zero at exponent zero is refused, unit or not.
    assert_eq!(
        failure("(0 m)^0"),
        arithmetic(Span::new(5, 6), RationalError::ZeroToThePowerOfZero)
    );
    assert_eq!(
        failure("(1 m - 1 m)^0"),
        arithmetic(Span::new(11, 12), RationalError::ZeroToThePowerOfZero)
    );
    // Zero to a positive power keeps working, and division by zero is unchanged.
    assert_eq!(textual("0 m^2"), "0 m^2");
    assert_eq!(textual("0 m * 0"), "0 m");
    assert_eq!(
        failure("1 / (0 m)"),
        arithmetic(Span::new(2, 3), RationalError::DivideByZero)
    );
}
