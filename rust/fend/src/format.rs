//! Text rendering for exact rationals.
//!
//! Three renderings are defined:
//!
//! - **Integer**: a value with denominator 1 prints as its numerator.
//! - **Fraction** ([`format_fraction`]): `num/den`, or the numerator alone when
//!   the value is a whole number.
//! - **Decimal** ([`format_auto`]): exact when the reduced denominator has only
//!   the prime factors 2 and 5, otherwise a repeating-decimal approximation
//!   marked with the [`APPROX_PREFIX`] `"approx. "` prefix.
//!
//! # Pinned rounding and carry behaviour
//!
//! A truncated expansion keeps exactly [`APPROX_DECIMAL_PLACES`] (10) fractional
//! digits, with trailing zeros retained. The value is rounded half away from
//! zero at the last kept digit: if the remaining fraction is at least half a
//! unit in the last place, one is added to the kept digits and carried left
//! through them and into the integer part when they are all nines.
//!
//! # Zero-digit branch
//!
//! When the integer part and all ten kept digits are zero, those digits are
//! dropped before rounding, exactly as the historical formatter did. The text is
//! then `1` if the remaining fraction rounds up and `0` otherwise, with no
//! fractional digits, no decimal point and no sign, even for negative values.
//! Values with any nonzero kept digit, and carries that run through ten nines
//! into the integer part, are rendered by the ordinary path above.
//!
//! All digit generation is integer long division. No floating point is
//! involved anywhere, so the digits are exact for the kept places.

use core::fmt;

use crate::rational::Rational;

/// Fractional digits kept by the repeating-decimal approximation.
pub const APPROX_DECIMAL_PLACES: usize = 10;

/// Prefix marking a decimal expansion that was truncated.
pub const APPROX_PREFIX: &str = "approx. ";

/// How a value should be rendered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatMode {
    /// Integers, exact terminating decimals, or an approximation.
    Auto,
    /// Reduced fraction `num/den`.
    Fraction,
}

/// Render `value` in the requested mode.
pub fn format(value: &Rational, mode: FormatMode) -> String {
    match mode {
        FormatMode::Auto => format_auto(value),
        FormatMode::Fraction => format_fraction(value),
    }
}

/// Render as an integer, an exact terminating decimal, or an approximation.
pub fn format_auto(value: &Rational) -> String {
    if value.is_integer() {
        return value.numerator().to_string();
    }
    if is_terminating(value.denominator()) {
        format_terminating(value)
    } else {
        format!("{APPROX_PREFIX}{}", format_repeating(value))
    }
}

/// Render as a reduced fraction. Whole numbers render as integers.
pub fn format_fraction(value: &Rational) -> String {
    if value.is_integer() {
        return value.numerator().to_string();
    }
    let sign = if value.is_negative() { "-" } else { "" };
    format!(
        "{sign}{}/{}",
        value.numerator().unsigned_abs(),
        value.denominator()
    )
}

/// Whether a denominator's only prime factors are 2 and 5, which is exactly
/// when the decimal expansion terminates.
fn is_terminating(den: u128) -> bool {
    let mut rest = den;
    while rest % 2 == 0 {
        rest /= 2;
    }
    while rest % 5 == 0 {
        rest /= 5;
    }
    rest == 1
}

/// Emit the exact decimal expansion of a value with a 2/5-only denominator.
///
/// The expansion terminates because every step removes a factor of 2 or 5 from
/// the denominator: `den` divides some power of ten, so the remainder reaches
/// zero after at most `max(v2(den), v5(den))` digits (at most 59 for a stored
/// denominator). Each step multiplies a remainder smaller than 10^18 by ten, so
/// it stays inside 128 bits.
fn format_terminating(value: &Rational) -> String {
    let den = value.denominator();
    let magnitude = value.numerator().unsigned_abs();
    let integer = magnitude / den;
    let mut rem = magnitude % den;
    let mut digits = String::new();
    while rem != 0 {
        rem *= 10;
        digits.push(char::from(b'0' + (rem / den) as u8));
        rem %= den;
    }
    let sign = if value.is_negative() { "-" } else { "" };
    format!("{sign}{integer}.{digits}")
}

/// Emit a 10-place repeating-decimal approximation with pinned rounding.
///
/// A value whose integer part and kept digits are all zero loses those digits
/// before rounding, so it renders as `1` (the remaining fraction rounded up) or
/// `0` (rounded down), with no decimal point and no sign.
fn format_repeating(value: &Rational) -> String {
    let den = value.denominator();
    let magnitude = value.numerator().unsigned_abs();
    let mut integer = magnitude / den;
    let mut rem = magnitude % den;
    let mut digits = [0u8; APPROX_DECIMAL_PLACES];
    for slot in digits.iter_mut() {
        rem *= 10;
        *slot = (rem / den) as u8;
        rem %= den;
    }

    // Round half away from zero at the last kept digit. `rem < den <= 10^18`,
    // so doubling it stays inside 128 bits.
    let round_up = rem * 2 >= den;

    // With no integer part and no nonzero kept digit, the kept digits are
    // dropped before rounding, so the carry lands in the integer part as a bare
    // `0` or `1`. This branch prints no sign, which is the historical output for
    // tiny magnitudes of either sign.
    if integer == 0 && digits.iter().all(|&digit| digit == 0) {
        return if round_up { "1" } else { "0" }.to_string();
    }

    if round_up {
        let mut index = digits.len();
        loop {
            if index == 0 {
                integer += 1;
                break;
            }
            index -= 1;
            if digits[index] == 9 {
                digits[index] = 0;
            } else {
                digits[index] += 1;
                break;
            }
        }
    }

    let mut rendered = String::new();
    if value.is_negative() {
        rendered.push('-');
    }
    rendered.push_str(&integer.to_string());
    rendered.push('.');
    for &digit in digits.iter() {
        rendered.push(char::from(b'0' + digit));
    }
    rendered
}

impl fmt::Display for Rational {
    /// Default rendering, identical to [`format_auto`].
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&format_auto(self))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ratio(num: i128, den: i128) -> Rational {
        Rational::new(num, den).expect("valid rational")
    }

    fn parse(text: &str) -> Rational {
        text.parse().expect("valid literal")
    }

    #[test]
    fn integers_render_without_a_point() {
        assert_eq!(format_auto(&Rational::ZERO), "0");
        assert_eq!(format_auto(&Rational::ONE), "1");
        assert_eq!(format_auto(&ratio(-42, 1)), "-42");
        assert_eq!(format_auto(&parse("9007199254740994")), "9007199254740994");
        assert_eq!(
            format_auto(&ratio(1_000_000_000_000_000_000, 1)),
            "1000000000000000000"
        );
        assert_eq!(format_fraction(&ratio(-42, 1)), "-42");
    }

    #[test]
    fn fraction_mode_is_reduced() {
        assert_eq!(format_fraction(&ratio(-7, 3)), "-7/3");
        assert_eq!(format_fraction(&ratio(7, 3)), "7/3");
        assert_eq!(format_fraction(&ratio(2, 4)), "1/2");
        assert_eq!(format_fraction(&Rational::ZERO), "0");
        assert_eq!(
            format_fraction(&ratio(1_000_000_000_000_000_000, 999_999_999_999_999_999)),
            "1000000000000000000/999999999999999999"
        );
    }

    #[test]
    fn format_mode_selects_the_rendering() {
        let third = ratio(1, 3);
        assert_eq!(format(&third, FormatMode::Auto), "approx. 0.3333333333");
        assert_eq!(format(&third, FormatMode::Fraction), "1/3");
    }

    #[test]
    fn terminating_decimals_are_exact() {
        assert_eq!(format_auto(&ratio(1, 8)), "0.125");
        assert_eq!(format_auto(&ratio(-1, 8)), "-0.125");
        assert_eq!(format_auto(&ratio(1, 2)), "0.5");
        assert_eq!(format_auto(&ratio(3, 2)), "1.5");
        assert_eq!(format_auto(&ratio(-7, 2)), "-3.5");
        assert_eq!(format_auto(&ratio(3, 10)), "0.3");
        assert_eq!(format_auto(&ratio(1, 1000)), "0.001");
        assert_eq!(format_auto(&ratio(5, 4)), "1.25");
    }

    #[test]
    fn small_terminating_values_keep_every_digit() {
        assert_eq!(format_auto(&ratio(1, 1024)), "0.0009765625");
        // 2^20 = 1048576, so the exact expansion needs 20 fractional digits.
        assert_eq!(format_auto(&ratio(1, 1_048_576)), "0.00000095367431640625");
        // 2^59 is the largest power of two that fits the stored bound.
        assert_eq!(
            format_auto(&ratio(1, 576_460_752_303_423_488)),
            "0.00000000000000000173472347597680709441192448139190673828125"
        );
        assert_eq!(
            format_auto(&ratio(-1, 576_460_752_303_423_488)),
            "-0.00000000000000000173472347597680709441192448139190673828125"
        );
        // 1/10^18 is exactly the smallest positive stored value.
        assert_eq!(
            format_auto(&ratio(1, 1_000_000_000_000_000_000)),
            "0.000000000000000001"
        );
        // A 2/5-only denominator with large factors still terminates exactly.
        assert_eq!(
            format_auto(&ratio(1, 122_070_312_500_000_000)),
            "0.000000000000000008192"
        );
    }

    #[test]
    fn repeating_decimals_are_ten_places() {
        assert_eq!(format_auto(&ratio(1, 3)), "approx. 0.3333333333");
        assert_eq!(format_auto(&ratio(-1, 3)), "approx. -0.3333333333");
        assert_eq!(format_auto(&ratio(2, 3)), "approx. 0.6666666667");
        assert_eq!(format_auto(&ratio(1, 7)), "approx. 0.1428571429");
        assert_eq!(format_auto(&ratio(7, 3)), "approx. 2.3333333333");
        assert_eq!(format_auto(&ratio(-7, 3)), "approx. -2.3333333333");
        assert_eq!(format_auto(&ratio(1, 6)), "approx. 0.1666666667");
        assert_eq!(format_auto(&ratio(10, 3)), "approx. 3.3333333333");
    }

    #[test]
    fn rounding_carries_into_the_integer_part() {
        assert_eq!(
            format_auto(&ratio(29_999_999_999, 30_000_000_000)),
            "approx. 1.0000000000"
        );
        assert_eq!(
            format_auto(&ratio(-29_999_999_999, 30_000_000_000)),
            "approx. -1.0000000000"
        );
        assert_eq!(format_auto(&ratio(10, 11)), "approx. 0.9090909091");
        // A carry that propagates through kept nines without reaching the
        // integer part: 0.19999999996... rounds up to 0.2.
        assert_eq!(
            format_auto(&ratio(5_999_999_999, 30_000_000_000)),
            "approx. 0.2000000000"
        );
        // A tail below half a unit in the last place leaves the digits alone.
        assert_eq!(format_auto(&ratio(1, 11)), "approx. 0.0909090909");
    }

    #[test]
    fn zero_digits_rounding_down_print_a_bare_zero() {
        // 1/30000000000 = 3.3e-11 rounds down at the tenth place. The ten kept
        // digits are all zero, so they are dropped and the rounded text is `0`
        // with no fractional digits and no sign.
        assert_eq!(format_auto(&ratio(1, 30_000_000_000)), "approx. 0");
        assert_eq!(format_auto(&ratio(-1, 30_000_000_000)), "approx. 0");
        assert_eq!(
            format_auto(&ratio(-1, 300_000_000_000_000_000)),
            "approx. 0"
        );
        assert_eq!(format_auto(&ratio(1, 300_000_000_000_000_000)), "approx. 0");
    }

    #[test]
    fn zero_digits_rounding_up_print_a_bare_one() {
        // 2/30000000000 = 6.6e-11 rounds up at the tenth place, but the kept
        // digits are all zero and are dropped first, so the text is `1` with no
        // point and no sign.
        assert_eq!(format_auto(&ratio(2, 30_000_000_000)), "approx. 1");
        assert_eq!(format_auto(&ratio(-2, 30_000_000_000)), "approx. 1");
    }

    #[test]
    fn a_nonzero_integer_part_keeps_the_zero_digits() {
        // Only a zero integer part takes the zero-digit branch: 90000000002 /
        // 30000000000 is 3.00000000006..., which keeps its ten zero digits and
        // its sign, so the carry lands in the tenth digit as 3.0000000001.
        assert_eq!(
            format_auto(&ratio(90_000_000_002, 30_000_000_000)),
            "approx. 3.0000000001"
        );
        assert_eq!(
            format_auto(&ratio(-90_000_000_002, 30_000_000_000)),
            "approx. -3.0000000001"
        );
    }

    #[test]
    fn display_uses_the_auto_rendering() {
        assert_eq!(format!("{}", ratio(1, 8)), "0.125");
        assert_eq!(format!("{}", ratio(1, 3)), "approx. 0.3333333333");
        assert_eq!(format!("{}", Rational::ZERO), "0");
    }
}
