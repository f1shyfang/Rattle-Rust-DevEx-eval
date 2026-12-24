//! Exact signed rational numbers with bounded storage.
//!
//! Every stored value is a reduced fraction `num / den` with `den > 0` and
//! `gcd(|num|, den) == 1`. Zero is canonical: `num == 0` implies `den == 1`
//! and no sign. Both `|num|` and `den` are at most [`MAX_MAGNITUDE`] (10^18),
//! and that bound is checked *after* every reduction, so a value is accepted
//! whenever its reduced form fits.
//!
//! Intermediates are 128-bit with explicit bounds. The product of two stored
//! magnitudes is at most 10^36, and a sum of two such products at most 2*10^36,
//! which fits both `i128` and `u128`; every step uses checked or bounded
//! arithmetic anyway and reports [`RationalError::OutOfRange`] instead of
//! wrapping. Arithmetic never falls back to floating point.
//!
//! Parsing accepts exact finite decimals and scientific notation. The
//! scientific exponent is bounded by [`MAX_SCIENTIFIC_EXPONENT`] (38) and the
//! significand by [`MAX_SIGNIFICANT_DIGITS`] (78), but a literal is rejected
//! only if its *reduced* form is out of range. The significand is kept as
//! decimal digits and reduced against 10^k before it has to fit 128 bits, so
//! wider unreduced forms are accepted: `500000000000000000e-20` (1/200), and
//! the exact decimal of 3/2^55, whose significand has 39 digits.

use core::cmp::Ordering;
use core::fmt;
use core::str::FromStr;

/// Largest supported magnitude for a stored numerator or denominator: 10^18.
pub const MAX_MAGNITUDE: u128 = 1_000_000_000_000_000_000;

/// Largest absolute exponent accepted by [`Rational::checked_pow`].
pub const MAX_POW_EXPONENT: u32 = 32;

/// Documented bound on the scientific-notation exponent accepted by parsing.
pub const MAX_SCIENTIFIC_EXPONENT: i64 = 38;

/// Bound on significant decimal digits of a parsed literal: 78.
///
/// Digits are counted after leading and trailing zeros are dropped, so the
/// digits that actually determine the value must fit in this budget. The bound
/// is a parser safety limit, not a representability test: the reduced form is
/// what has to fit the stored bounds. No representable terminating value needs
/// more, because `|num| <= 10^18` allows at most 19 integer digits and a
/// denominator of at most 10^18 allows at most 59 fractional digits
/// (`2^59 <= 10^18 < 2^60`), so the longest exact expansion has 19 + 59 = 78
/// digits.
pub const MAX_SIGNIFICANT_DIGITS: usize = 78;

/// Errors produced by exact rational arithmetic and construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RationalError {
    /// A divisor was zero, or a negative power was taken of zero.
    DivideByZero,
    /// Zero was raised to the power zero, which is undefined.
    ZeroToThePowerOfZero,
    /// The exact result does not fit the stored bounds.
    OutOfRange,
    /// An exponent outside `[-MAX_POW_EXPONENT, MAX_POW_EXPONENT]` was used.
    ExponentOutOfRange,
}

impl fmt::Display for RationalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            RationalError::DivideByZero => "division by zero",
            RationalError::ZeroToThePowerOfZero => "zero to the power of zero is undefined",
            RationalError::OutOfRange => "value is out of the supported range",
            RationalError::ExponentOutOfRange => "exponent is outside the supported range",
        };
        f.write_str(message)
    }
}

impl std::error::Error for RationalError {}

/// Errors produced when parsing a decimal or scientific literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// The literal was empty.
    Empty,
    /// A character that is not a sign, digit, decimal point or exponent marker.
    InvalidCharacter(char),
    /// The literal had a sign, point or exponent but no mantissa digits.
    MissingDigits,
    /// An exponent marker with no exponent digits.
    MalformedExponent,
    /// The scientific exponent exceeds [`MAX_SCIENTIFIC_EXPONENT`].
    ExponentOutOfRange,
    /// More than [`MAX_SIGNIFICANT_DIGITS`] significant digits.
    TooManySignificantDigits,
    /// The value is not representable with the stored bounds.
    OutOfRange,
}

impl From<RationalError> for ParseError {
    fn from(error: RationalError) -> Self {
        match error {
            RationalError::OutOfRange => ParseError::OutOfRange,
            RationalError::ExponentOutOfRange => ParseError::ExponentOutOfRange,
            // Parsing never divides or powers, so these arms are unreachable in
            // practice.
            RationalError::DivideByZero | RationalError::ZeroToThePowerOfZero => {
                ParseError::OutOfRange
            }
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Empty => f.write_str("empty literal"),
            ParseError::InvalidCharacter(c) => write!(f, "invalid character {c:?}"),
            ParseError::MissingDigits => f.write_str("no digits in mantissa"),
            ParseError::MalformedExponent => f.write_str("exponent has no digits"),
            ParseError::ExponentOutOfRange => f.write_str("scientific exponent out of range"),
            ParseError::TooManySignificantDigits => f.write_str("too many significant digits"),
            ParseError::OutOfRange => f.write_str("value is out of the supported range"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Largest Euclidean common divisor of two magnitudes.
fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let remainder = a % b;
        a = b;
        b = remainder;
    }
    a
}

/// The largest power of `base` up to `exp` as a `u128`, or `None` on overflow.
fn checked_pow(base: u128, exp: u128) -> Option<u128> {
    let exp = u32::try_from(exp).ok()?;
    base.checked_pow(exp)
}

/// Convert a decimal digit string, most significant first, to a `u128`, or
/// `None` if the value does not fit.
fn digits_to_u128(digits: &[u8]) -> Option<u128> {
    let mut value: u128 = 0;
    for &digit in digits {
        value = value.checked_mul(10)?.checked_add(u128::from(digit))?;
    }
    Some(value)
}

/// Divide a decimal digit string in place by a small exact divisor.
///
/// The caller only passes a divisor that divides the value exactly, and only 2
/// or 5, so each quotient digit stays a single decimal digit. Leading zeros left
/// by the division are dropped; at least one digit always remains, because the
/// quotient of a nonzero value is nonzero.
fn divide_digits_in_place(digits: &mut Vec<u8>, divisor: u32) {
    let mut remainder: u32 = 0;
    for digit in digits.iter_mut() {
        let current = remainder * 10 + u32::from(*digit);
        *digit = (current / divisor) as u8;
        remainder = current % divisor;
    }
    while digits.len() > 1 && digits[0] == 0 {
        digits.remove(0);
    }
}

/// An exact signed rational in reduced form.
///
/// # Invariants
///
/// - `den >= 1`
/// - `gcd(num.unsigned_abs(), den) == 1`
/// - `num.unsigned_abs() <= MAX_MAGNITUDE` and `den <= MAX_MAGNITUDE`
/// - `num == 0` implies `den == 1` (canonical zero, no sign)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rational {
    num: i128,
    den: u128,
}

impl Rational {
    /// The canonical zero `0/1`.
    pub const ZERO: Rational = Rational { num: 0, den: 1 };

    /// The value `1/1`.
    pub const ONE: Rational = Rational { num: 1, den: 1 };

    /// Build a rational from an integer numerator and denominator.
    ///
    /// The result is reduced and canonicalised; a negative denominator moves
    /// its sign onto the numerator.
    pub fn new(numerator: i128, denominator: i128) -> Result<Self, RationalError> {
        if denominator == 0 {
            return Err(RationalError::DivideByZero);
        }
        let magnitude = numerator.unsigned_abs();
        let den = denominator.unsigned_abs();
        let negative = (numerator < 0) != (denominator < 0);
        Self::from_parts(negative, magnitude, den)
    }

    /// Build the integer `value/1`.
    pub fn from_integer(value: i128) -> Result<Self, RationalError> {
        Self::from_parts(value < 0, value.unsigned_abs(), 1)
    }

    /// Build a value from an already-reduced pair, for compile-time tables.
    ///
    /// The caller guarantees the invariants of [`Rational`]: `den >= 1`, a
    /// coprime pair, both magnitudes within [`MAX_MAGNITUDE`], and `num == 0`
    /// only with `den == 1`. Nothing is reduced or checked here, which is what
    /// makes the constructor usable in a `const` context; the unit table's test
    /// pins every constant it builds against [`Rational::new`].
    pub const fn from_reduced_parts(num: i128, den: u128) -> Self {
        Rational { num, den }
    }

    /// Reduce `negative * magnitude / den` and check the stored bounds.
    ///
    /// This is the single construction point: every arithmetic operation routes
    /// through it, so range checks always happen after reduction.
    fn from_parts(negative: bool, magnitude: u128, den: u128) -> Result<Self, RationalError> {
        if den == 0 {
            return Err(RationalError::DivideByZero);
        }
        if magnitude == 0 {
            return Ok(Rational::ZERO);
        }
        let divisor = gcd(magnitude, den);
        let numer = magnitude / divisor;
        let denom = den / divisor;
        if numer > MAX_MAGNITUDE || denom > MAX_MAGNITUDE {
            return Err(RationalError::OutOfRange);
        }
        let signed = if negative {
            -(numer as i128)
        } else {
            numer as i128
        };
        Ok(Rational {
            num: signed,
            den: denom,
        })
    }

    /// The signed numerator. Zero is never negative.
    pub fn numerator(self) -> i128 {
        self.num
    }

    /// The positive denominator.
    pub fn denominator(self) -> u128 {
        self.den
    }

    /// Whether this value is zero.
    pub fn is_zero(self) -> bool {
        self.num == 0
    }

    /// Whether this value is a whole number.
    pub fn is_integer(self) -> bool {
        self.den == 1
    }

    /// Whether this value is strictly negative.
    pub fn is_negative(self) -> bool {
        self.num < 0
    }

    /// The absolute value.
    pub fn abs(self) -> Rational {
        Rational {
            num: self.num.abs(),
            den: self.den,
        }
    }

    /// Exact addition.
    ///
    /// `|num * den| <= 10^36` and the denominator product is at most 10^36, so
    /// both intermediates fit 128 bits; the sum of the two scaled numerators is
    /// at most 2*10^36, also within `i128`.
    pub fn checked_add(self, rhs: Rational) -> Result<Self, RationalError> {
        let left = self
            .num
            .checked_mul(rhs.den as i128)
            .ok_or(RationalError::OutOfRange)?;
        let right = rhs
            .num
            .checked_mul(self.den as i128)
            .ok_or(RationalError::OutOfRange)?;
        let sum = left.checked_add(right).ok_or(RationalError::OutOfRange)?;
        let den = self
            .den
            .checked_mul(rhs.den)
            .ok_or(RationalError::OutOfRange)?;
        Self::from_signed(sum, den)
    }

    /// Exact subtraction.
    pub fn checked_sub(self, rhs: Rational) -> Result<Self, RationalError> {
        let left = self
            .num
            .checked_mul(rhs.den as i128)
            .ok_or(RationalError::OutOfRange)?;
        let right = rhs
            .num
            .checked_mul(self.den as i128)
            .ok_or(RationalError::OutOfRange)?;
        let difference = left.checked_sub(right).ok_or(RationalError::OutOfRange)?;
        let den = self
            .den
            .checked_mul(rhs.den)
            .ok_or(RationalError::OutOfRange)?;
        Self::from_signed(difference, den)
    }

    /// Exact multiplication.
    pub fn checked_mul(self, rhs: Rational) -> Result<Self, RationalError> {
        let num = self
            .num
            .checked_mul(rhs.num)
            .ok_or(RationalError::OutOfRange)?;
        let den = self
            .den
            .checked_mul(rhs.den)
            .ok_or(RationalError::OutOfRange)?;
        Self::from_signed(num, den)
    }

    /// Exact division. Dividing by zero is an error.
    pub fn checked_div(self, rhs: Rational) -> Result<Self, RationalError> {
        if rhs.num == 0 {
            return Err(RationalError::DivideByZero);
        }
        let num = self
            .num
            .checked_mul(rhs.den as i128)
            .ok_or(RationalError::OutOfRange)?;
        let den = self
            .den
            .checked_mul(rhs.num.unsigned_abs())
            .ok_or(RationalError::OutOfRange)?;
        let negative = (num < 0) != (rhs.num < 0);
        Self::from_parts(negative, num.unsigned_abs(), den)
    }

    /// The multiplicative inverse, or [`RationalError::DivideByZero`] for zero.
    pub fn checked_recip(self) -> Result<Self, RationalError> {
        if self.num == 0 {
            return Err(RationalError::DivideByZero);
        }
        Self::from_parts(self.num < 0, self.den, self.num.unsigned_abs())
    }

    /// Exact integer power with `|exponent| <= MAX_POW_EXPONENT` (32).
    ///
    /// Uses binary exponentiation and reduces after each step, so intermediate
    /// powers stay as small as the stored form allows. `x^0` is 1 for every
    /// nonzero `x`; `0^0` is [`RationalError::ZeroToThePowerOfZero`] because the
    /// comparator and the pinned reference both refuse it, and `0^-n` is
    /// [`RationalError::DivideByZero`]. Zero itself keeps its positive powers,
    /// so `0^1`, `0^2` and `0^32` are all exactly zero.
    pub fn checked_pow(self, exponent: i32) -> Result<Self, RationalError> {
        let magnitude = exponent.unsigned_abs();
        if magnitude > MAX_POW_EXPONENT {
            return Err(RationalError::ExponentOutOfRange);
        }
        if magnitude == 0 {
            if self.num == 0 {
                return Err(RationalError::ZeroToThePowerOfZero);
            }
            return Ok(Rational::ONE);
        }
        let mut base = if exponent < 0 {
            self.checked_recip()?
        } else {
            self
        };
        let mut accumulator = Rational::ONE;
        let mut remaining = magnitude;
        while remaining > 0 {
            if remaining & 1 == 1 {
                accumulator = accumulator.checked_mul(base)?;
            }
            remaining >>= 1;
            if remaining > 0 {
                base = base.checked_mul(base)?;
            }
        }
        Ok(accumulator)
    }

    /// Reduce a numerator that may carry a sign directly (arithmetic results).
    fn from_signed(num: i128, den: u128) -> Result<Self, RationalError> {
        Self::from_parts(num < 0, num.unsigned_abs(), den)
    }

    /// Parse an exact decimal literal, optionally with a scientific exponent.
    ///
    /// Grammar: `[+-] ( digits [ "." [ digits ] ] | "." digits ) [ ("e"|"E") [+-] digits ]`.
    ///
    /// Leading and trailing whitespace is not accepted. The scientific
    /// exponent must satisfy `|exponent| <= MAX_SCIENTIFIC_EXPONENT` (38); the
    /// limit is skipped only when the mantissa is zero, since the value is
    /// exactly zero whatever the exponent. The significand is kept as decimal
    /// digits with its trailing zeros set aside, and it is reduced against 10^k
    /// before it has to fit 128 bits, so only the reduced form has to be
    /// representable. A wide unreduced form such as `500000000000000000e-20`
    /// (= 1/200) and the 39-digit exact decimal of 3/2^55 are both accepted.
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        if text.is_empty() {
            return Err(ParseError::Empty);
        }
        let mut chars = text.chars().peekable();
        let mut negative = false;
        match chars.peek() {
            Some('+') => {
                chars.next();
            }
            Some('-') => {
                negative = true;
                chars.next();
            }
            _ => {}
        }

        // Significant digits of the mantissa, most significant first, with no
        // leading or trailing zeros. Keeping digits rather than an integer lets
        // a literal whose significand is wider than 128 bits still parse when
        // its reduced form fits.
        let mut digits: Vec<u8> = Vec::new();
        // Trailing zeros seen since the last significant digit; they are folded
        // into `digits` only when a significant digit follows, which keeps the
        // vector as long as the significant part and no longer.
        let mut pending_zeros: usize = 0;
        let mut digits_seen: usize = 0;
        let mut fraction_digits: i64 = 0;
        let mut seen_point = false;
        let mut has_exponent = false;

        for c in chars.by_ref() {
            match c {
                '0'..='9' => {
                    digits_seen += 1;
                    if seen_point {
                        fraction_digits += 1;
                    }
                    let digit = c as u32 - '0' as u32;
                    if digit == 0 {
                        if !digits.is_empty() {
                            pending_zeros += 1;
                        }
                        continue;
                    }
                    let width = digits.len() + pending_zeros + 1;
                    if width > MAX_SIGNIFICANT_DIGITS {
                        return Err(ParseError::TooManySignificantDigits);
                    }
                    // Fill in the zeros that turned out to be interior ones.
                    digits.resize(width - 1, 0);
                    digits.push(digit as u8);
                    pending_zeros = 0;
                }
                '.' => {
                    if seen_point {
                        return Err(ParseError::InvalidCharacter('.'));
                    }
                    seen_point = true;
                }
                'e' | 'E' => {
                    has_exponent = true;
                    break;
                }
                other => return Err(ParseError::InvalidCharacter(other)),
            }
        }

        if digits_seen == 0 {
            return Err(ParseError::MissingDigits);
        }

        let mut exponent: i64 = 0;
        let mut exponent_too_large = false;
        if has_exponent {
            let mut exponent_negative = false;
            match chars.peek() {
                Some('+') => {
                    chars.next();
                }
                Some('-') => {
                    exponent_negative = true;
                    chars.next();
                }
                _ => {}
            }
            let mut exponent_digits = 0;
            for c in chars.by_ref() {
                let digit = match c {
                    '0'..='9' => c as u32 - '0' as u32,
                    other => return Err(ParseError::InvalidCharacter(other)),
                };
                exponent_digits += 1;
                exponent = match exponent
                    .checked_mul(10)
                    .and_then(|scaled| scaled.checked_add(i64::from(digit)))
                {
                    Some(value) => value,
                    None => {
                        exponent_too_large = true;
                        0
                    }
                };
            }
            if exponent_digits == 0 {
                return Err(ParseError::MalformedExponent);
            }
            if exponent_negative {
                exponent = -exponent;
            }
        }

        if digits.is_empty() {
            return Ok(Rational::ZERO);
        }
        if exponent_too_large || exponent.unsigned_abs() > MAX_SCIENTIFIC_EXPONENT as u64 {
            return Err(ParseError::ExponentOutOfRange);
        }

        // value = digits * 10^(exponent + pending_zeros - fraction_digits)
        let scale: i128 =
            i128::from(exponent) + pending_zeros as i128 - i128::from(fraction_digits);
        if scale >= 0 {
            // The value is an integer at least as large as the digit string, so
            // a significand that does not fit 128 bits cannot reduce into range.
            let factor = checked_pow(10, scale as u128).ok_or(ParseError::OutOfRange)?;
            let magnitude = digits_to_u128(&digits)
                .and_then(|value| value.checked_mul(factor))
                .ok_or(ParseError::OutOfRange)?;
            Self::from_parts(negative, magnitude, 1).map_err(ParseError::from)
        } else {
            // Reduce before the significand has to fit 128 bits. Dividing the
            // digit string by the 2s and 5s it shares with 10^k (at most k of
            // each) leaves a coprime numerator and denominator without ever
            // materialising an unreduced 10^k, so only the reduced parts go
            // through the checked 128-bit arithmetic.
            let k = u32::try_from(scale.unsigned_abs()).map_err(|_| ParseError::OutOfRange)?;
            let mut twos: u32 = 0;
            while twos < k && digits.last().is_some_and(|digit| digit % 2 == 0) {
                divide_digits_in_place(&mut digits, 2);
                twos += 1;
            }
            let mut fives: u32 = 0;
            while fives < k
                && digits
                    .last()
                    .is_some_and(|digit| *digit == 0 || *digit == 5)
            {
                divide_digits_in_place(&mut digits, 5);
                fives += 1;
            }
            let num = digits_to_u128(&digits).ok_or(ParseError::OutOfRange)?;
            let den_pow2 = checked_pow(2, u128::from(k - twos)).ok_or(ParseError::OutOfRange)?;
            let den_pow5 = checked_pow(5, u128::from(k - fives)).ok_or(ParseError::OutOfRange)?;
            let den = den_pow2
                .checked_mul(den_pow5)
                .ok_or(ParseError::OutOfRange)?;
            Self::from_parts(negative, num, den).map_err(ParseError::from)
        }
    }
}

impl FromStr for Rational {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Rational::parse(text)
    }
}

impl core::ops::Neg for Rational {
    type Output = Rational;

    /// Negation. The magnitude bound is symmetric and `|num| <= 10^18` fits
    /// `i128`, so negating a valid value is always valid.
    fn neg(self) -> Rational {
        Rational {
            num: -self.num,
            den: self.den,
        }
    }
}

impl Ord for Rational {
    fn cmp(&self, other: &Self) -> Ordering {
        // Both cross products are at most 10^36 and fit `i128`.
        let left = self.num * other.den as i128;
        let right = other.num * self.den as i128;
        left.cmp(&right)
    }
}

impl PartialOrd for Rational {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ratio(num: i128, den: i128) -> Rational {
        Rational::new(num, den).expect("valid rational")
    }

    #[test]
    fn reduces_to_lowest_terms() {
        assert_eq!(ratio(6, 8), ratio(3, 4));
        assert_eq!(ratio(6, 8).numerator(), 3);
        assert_eq!(ratio(6, 8).denominator(), 4);
        assert_eq!(ratio(-6, 8), ratio(3, -4));
        assert_eq!(
            ratio(1_000_000_000_000_000_000, 1_000_000_000_000_000_000),
            Rational::ONE
        );
    }

    #[test]
    fn zero_is_canonical_and_unsigned() {
        let zero = ratio(0, 5);
        assert_eq!(zero, Rational::ZERO);
        assert_eq!(zero.numerator(), 0);
        assert_eq!(zero.denominator(), 1);
        assert!(!zero.is_negative());
        assert_eq!(-zero, Rational::ZERO);
        assert_eq!(
            ratio(-1, 1).checked_sub(ratio(-1, 1)).unwrap(),
            Rational::ZERO
        );
    }

    #[test]
    fn denominator_sign_moves_to_numerator() {
        assert_eq!(ratio(1, -2), ratio(-1, 2));
        assert_eq!(ratio(-1, -2), ratio(1, 2));
        assert!(ratio(1, -2).is_negative());
    }

    #[test]
    fn division_by_zero_is_rejected() {
        assert_eq!(Rational::new(1, 0), Err(RationalError::DivideByZero));
        assert_eq!(
            ratio(1, 2).checked_div(Rational::ZERO),
            Err(RationalError::DivideByZero)
        );
        assert_eq!(
            Rational::ZERO.checked_recip(),
            Err(RationalError::DivideByZero)
        );
        assert_eq!(
            Rational::ZERO.checked_pow(-1),
            Err(RationalError::DivideByZero)
        );
    }

    #[test]
    fn exact_addition_and_subtraction() {
        assert_eq!(ratio(1, 3).checked_add(ratio(1, 6)).unwrap(), ratio(1, 2));
        assert_eq!(
            ratio(1, 3).checked_sub(ratio(1, 3)).unwrap(),
            Rational::ZERO
        );
        assert_eq!(ratio(1, 3).checked_sub(ratio(1, 2)).unwrap(), ratio(-1, 6));
        // 0.1 + 0.2 is exactly 3/10, not a binary approximation.
        let tenth = "0.1".parse::<Rational>().unwrap();
        let fifth = "0.2".parse::<Rational>().unwrap();
        assert_eq!(tenth.checked_add(fifth).unwrap(), ratio(3, 10));
        // 9007199254740993 + 1 stays exact above the f64 integer limit.
        let big = "9007199254740993".parse::<Rational>().unwrap();
        assert_eq!(
            big.checked_add(Rational::ONE).unwrap(),
            "9007199254740994".parse::<Rational>().unwrap()
        );
    }

    #[test]
    fn exact_multiplication_and_division() {
        assert_eq!(ratio(2, 3).checked_mul(ratio(3, 2)).unwrap(), Rational::ONE);
        assert_eq!(ratio(1, 3).checked_mul(ratio(3, 1)).unwrap(), Rational::ONE);
        assert_eq!(ratio(2, 3).checked_div(ratio(4, 9)).unwrap(), ratio(3, 2));
        assert_eq!(ratio(1, 2).checked_div(ratio(-1, 4)).unwrap(), ratio(-2, 1));
    }

    #[test]
    fn stored_bound_is_inclusive() {
        let max = ratio(1_000_000_000_000_000_000, 1);
        assert_eq!(max.numerator(), 1_000_000_000_000_000_000);
        assert_eq!(
            Rational::new(1_000_000_000_000_000_001, 1),
            Err(RationalError::OutOfRange)
        );
        assert_eq!(
            Rational::new(1, 1_000_000_000_000_000_001),
            Err(RationalError::OutOfRange)
        );
        assert_eq!(
            Rational::new(1, 1_000_000_000_000_000_000)
                .unwrap()
                .denominator(),
            1_000_000_000_000_000_000
        );
    }

    #[test]
    fn reduction_rescues_wide_inputs() {
        // 2*10^18 / 2 reduces to 10^18, which is representable.
        assert_eq!(
            Rational::new(2_000_000_000_000_000_000, 2).unwrap(),
            ratio(1_000_000_000_000_000_000, 1)
        );
        // 3*10^18 / 6 reduces to 5*10^17.
        assert_eq!(
            Rational::new(3_000_000_000_000_000_000, 6).unwrap(),
            ratio(500_000_000_000_000_000, 1)
        );
    }

    #[test]
    fn addition_overflow_is_reported() {
        let max = ratio(1_000_000_000_000_000_000, 1);
        assert_eq!(
            max.checked_add(Rational::ONE),
            Err(RationalError::OutOfRange)
        );
        assert_eq!(
            ratio(-1_000_000_000_000_000_000, 1).checked_sub(Rational::ONE),
            Err(RationalError::OutOfRange)
        );
    }

    #[test]
    fn multiplication_overflow_is_reported() {
        let max = ratio(1_000_000_000_000_000_000, 1);
        assert_eq!(max.checked_mul(ratio(2, 1)), Err(RationalError::OutOfRange));
        // 10^9 * 10^9 hits the bound exactly.
        assert_eq!(
            ratio(1_000_000_000, 1)
                .checked_mul(ratio(1_000_000_000, 1))
                .unwrap(),
            max
        );
        // 10^18 * 10^18 needs a 10^36 numerator that cannot reduce.
        assert_eq!(max.checked_mul(max), Err(RationalError::OutOfRange));
        // Cancellation keeps products in range: (10^18 / 10^18) * 10^18 = 10^18.
        assert_eq!(
            ratio(1_000_000_000_000_000_000, 1_000_000_000_000_000_000)
                .checked_mul(max)
                .unwrap(),
            max
        );
    }

    #[test]
    fn negation_keeps_bounds() {
        assert_eq!(
            -ratio(1_000_000_000_000_000_000, 1),
            ratio(-1_000_000_000_000_000_000, 1)
        );
        assert_eq!(-(-ratio(7, 3)), ratio(7, 3));
        assert_eq!(-ratio(7, 3), ratio(-7, 3));
        assert_eq!(ratio(-7, 3).abs(), ratio(7, 3));
    }

    #[test]
    fn powers_are_exact() {
        assert_eq!(ratio(2, 3).checked_pow(0).unwrap(), Rational::ONE);
        assert_eq!(
            ratio(0, 1).checked_pow(0),
            Err(RationalError::ZeroToThePowerOfZero)
        );
        assert_eq!(ratio(0, 1).checked_pow(1).unwrap(), Rational::ZERO);
        assert_eq!(ratio(0, 1).checked_pow(32).unwrap(), Rational::ZERO);
        assert_eq!(
            ratio(0, 1).checked_pow(-1),
            Err(RationalError::DivideByZero)
        );
        assert_eq!(ratio(2, 3).checked_pow(1).unwrap(), ratio(2, 3));
        assert_eq!(ratio(2, 3).checked_pow(2).unwrap(), ratio(4, 9));
        assert_eq!(ratio(2, 3).checked_pow(-2).unwrap(), ratio(9, 4));
        assert_eq!(ratio(-2, 3).checked_pow(3).unwrap(), ratio(-8, 27));
        assert_eq!(ratio(-2, 3).checked_pow(2).unwrap(), ratio(4, 9));
        assert_eq!(ratio(1, 2).checked_pow(32).unwrap().denominator(), 1 << 32);
        assert_eq!(ratio(1, 3).checked_pow(-1).unwrap(), ratio(3, 1));
    }

    #[test]
    fn power_limits_and_overflow() {
        assert_eq!(
            ratio(2, 3).checked_pow(MAX_POW_EXPONENT as i32 + 1),
            Err(RationalError::ExponentOutOfRange)
        );
        assert_eq!(
            ratio(2, 3).checked_pow(-(MAX_POW_EXPONENT as i32) - 1),
            Err(RationalError::ExponentOutOfRange)
        );
        // 3^32 ≈ 1.85e15 fits; 3^33 does not.
        assert!(ratio(1, 3).checked_pow(32).is_ok());
        assert_eq!(
            ratio(1, 3).checked_pow(33),
            Err(RationalError::ExponentOutOfRange)
        );
        // 10^18 fits, 10^19 does not.
        assert_eq!(
            ratio(10, 1).checked_pow(18).unwrap(),
            ratio(1_000_000_000_000_000_000, 1)
        );
        assert_eq!(ratio(10, 1).checked_pow(19), Err(RationalError::OutOfRange));
        assert_eq!(
            ratio(2, 1).checked_pow(32).unwrap(),
            ratio(4_294_967_296, 1)
        );
    }

    #[test]
    fn ordering_is_exact() {
        assert!(ratio(1, 3) < ratio(1, 2));
        assert!(ratio(-1, 3) < ratio(1, 1_000_000_000_000_000_000));
        assert!(ratio(1_000_000_000_000_000_000, 1) > ratio(999_999_999_999_999_999, 1));
        assert_eq!(ratio(2, 4).cmp(&ratio(1, 2)), Ordering::Equal);
    }

    #[test]
    fn parses_plain_decimals() {
        assert_eq!(Rational::parse("0").unwrap(), Rational::ZERO);
        assert_eq!(Rational::parse("1").unwrap(), Rational::ONE);
        assert_eq!(Rational::parse("42").unwrap(), ratio(42, 1));
        assert_eq!(Rational::parse("0.5").unwrap(), ratio(1, 2));
        assert_eq!(Rational::parse("-0.5").unwrap(), ratio(-1, 2));
        assert_eq!(Rational::parse("+0.5").unwrap(), ratio(1, 2));
        assert_eq!(Rational::parse(".5").unwrap(), ratio(1, 2));
        assert_eq!(Rational::parse("-.5").unwrap(), ratio(-1, 2));
        assert_eq!(Rational::parse("5.").unwrap(), ratio(5, 1));
        assert_eq!(Rational::parse("0.1").unwrap(), ratio(1, 10));
        assert_eq!(Rational::parse("0.125").unwrap(), ratio(1, 8));
        assert_eq!(Rational::parse("0.333").unwrap(), ratio(333, 1000));
        assert_eq!(Rational::parse("-0.000").unwrap(), Rational::ZERO);
        assert_eq!(Rational::parse("000123").unwrap(), ratio(123, 1));
    }

    #[test]
    fn parses_scientific_notation() {
        assert_eq!(Rational::parse("1e0").unwrap(), Rational::ONE);
        assert_eq!(Rational::parse("1E3").unwrap(), ratio(1000, 1));
        assert_eq!(Rational::parse("1.5e2").unwrap(), ratio(150, 1));
        assert_eq!(
            Rational::parse("1e-18").unwrap(),
            ratio(1, 1_000_000_000_000_000_000)
        );
        assert_eq!(Rational::parse("-2.5e-1").unwrap(), ratio(-1, 4));
        assert_eq!(Rational::parse("1e+2").unwrap(), ratio(100, 1));
        assert_eq!(
            Rational::parse("9223372036854775807e0"),
            Err(ParseError::OutOfRange)
        );
    }

    #[test]
    fn scientific_exponent_bound_is_38() {
        // In-bound exponents are parsed exactly, then range-checked after
        // reduction: 10^38 and 1/10^38 are simply too large to store.
        assert_eq!(Rational::parse("1e38").unwrap_err(), ParseError::OutOfRange);
        assert_eq!(
            Rational::parse("1e-38").unwrap_err(),
            ParseError::OutOfRange
        );
        // Out-of-bound exponents are rejected as syntax, before any arithmetic.
        assert_eq!(
            Rational::parse("1e39").unwrap_err(),
            ParseError::ExponentOutOfRange
        );
        assert_eq!(
            Rational::parse("1e-39").unwrap_err(),
            ParseError::ExponentOutOfRange
        );
        // Exponent digits are bounded even when they overflow i64.
        assert_eq!(
            Rational::parse("1e999999999999999999999999").unwrap_err(),
            ParseError::ExponentOutOfRange
        );
        // Zero ignores the exponent entirely.
        assert_eq!(Rational::parse("0e999999").unwrap(), Rational::ZERO);
    }

    #[test]
    fn parses_values_whose_unreduced_form_is_wide() {
        // 5*10^17 / 10^20 = 1/200: the unreduced denominator needs 10^20.
        assert_eq!(
            Rational::parse("500000000000000000e-20").unwrap(),
            ratio(1, 200)
        );
        assert_eq!(
            Rational::parse("1000e-21").unwrap(),
            ratio(1, 1_000_000_000_000_000_000)
        );
        // Trailing zeros never consume the significant-digit budget.
        assert_eq!(
            Rational::parse("1.0000000000000000000000000000000000000000").unwrap(),
            Rational::ONE
        );
        assert_eq!(
            Rational::parse("0.000000000000000001000").unwrap(),
            ratio(1, 1_000_000_000_000_000_000)
        );
        // 10^21 / 10^22 is 1/10; the unreduced numerator needs 22 digits and the
        // unreduced denominator would need 10^22, both wider than the stored cap.
        assert_eq!(
            Rational::parse("1000000000000000000000e-22").unwrap(),
            ratio(1, 10)
        );
        // The same long significand with extra trailing zeros: those zeros stay
        // out of the digit budget and shift the exponent back.
        assert_eq!(
            Rational::parse("0.00000000000000008326672684688674053177237510681152343750000")
                .unwrap(),
            ratio(3, 36_028_797_018_963_968)
        );
    }

    #[test]
    fn parses_a_long_exactly_representable_decimal() {
        // 3/2^55 = 3*5^55 / 10^55, so its exact decimal has 55 fractional digits
        // and a 39-digit significand. That significand does not fit 128 bits, but
        // the reduced parts do: 3 and 2^55 = 36028797018963968.
        let exact = "0.0000000000000000832667268468867405317723751068115234375";
        let value = Rational::parse(exact).unwrap();
        assert_eq!(value, ratio(3, 36_028_797_018_963_968));
        assert_eq!(value.numerator(), 3);
        assert_eq!(value.denominator(), 1 << 55);
        // The exact decimal renders back to the same digits.
        assert_eq!(crate::format::format_auto(&value), exact);
    }

    #[test]
    fn rejects_the_next_power_of_two_past_the_cap() {
        // 3/2^60 differs from 3/2^55 only in the exponent of two. Its 43-digit
        // significand reduces to the same numerator 3, but the reduced
        // denominator 2^60 = 1152921504606846976 is above 10^18.
        assert_eq!(
            Rational::parse("0.000000000000000002602085213965210641617886722087860107421875")
                .unwrap_err(),
            ParseError::OutOfRange
        );
        // One extra tail digit leaves a 44-digit significand that is odd and not
        // a multiple of five, so nothing cancels and the reduced numerator alone
        // is out of range.
        assert_eq!(
            Rational::parse("0.0000000000000000026020852139652106416178867220878601074218751")
                .unwrap_err(),
            ParseError::OutOfRange
        );
    }

    #[test]
    fn parse_boundaries_match_the_stored_cap() {
        assert_eq!(
            Rational::parse("1000000000000000000").unwrap(),
            ratio(1_000_000_000_000_000_000, 1)
        );
        assert_eq!(
            Rational::parse("1000000000000000001").unwrap_err(),
            ParseError::OutOfRange
        );
        assert_eq!(
            Rational::parse("0.000000000000000001").unwrap(),
            ratio(1, 1_000_000_000_000_000_000)
        );
        assert_eq!(
            Rational::parse("0.0000000000000000001").unwrap_err(),
            ParseError::OutOfRange
        );
    }

    #[test]
    fn rejects_malformed_input() {
        assert_eq!(Rational::parse(""), Err(ParseError::Empty));
        assert_eq!(Rational::parse("+"), Err(ParseError::MissingDigits));
        assert_eq!(Rational::parse("-"), Err(ParseError::MissingDigits));
        assert_eq!(Rational::parse("."), Err(ParseError::MissingDigits));
        assert_eq!(
            Rational::parse("1.2.3"),
            Err(ParseError::InvalidCharacter('.'))
        );
        assert_eq!(
            Rational::parse("--1"),
            Err(ParseError::InvalidCharacter('-'))
        );
        assert_eq!(
            Rational::parse("1-2"),
            Err(ParseError::InvalidCharacter('-'))
        );
        assert_eq!(
            Rational::parse("1 2"),
            Err(ParseError::InvalidCharacter(' '))
        );
        assert_eq!(
            Rational::parse(" 1"),
            Err(ParseError::InvalidCharacter(' '))
        );
        assert_eq!(
            Rational::parse("abc"),
            Err(ParseError::InvalidCharacter('a'))
        );
        assert_eq!(
            Rational::parse("0x10"),
            Err(ParseError::InvalidCharacter('x'))
        );
        assert_eq!(Rational::parse("1e"), Err(ParseError::MalformedExponent));
        assert_eq!(Rational::parse("1e+"), Err(ParseError::MalformedExponent));
        assert_eq!(Rational::parse("e5"), Err(ParseError::MissingDigits));
        assert_eq!(
            Rational::parse("1e2.5"),
            Err(ParseError::InvalidCharacter('.'))
        );
        assert_eq!(
            Rational::parse("1/2"),
            Err(ParseError::InvalidCharacter('/'))
        );
        // 42 significant digits fit the budget, so the literal is judged by the
        // stored range: its magnitude is far above 10^18.
        assert_eq!(
            Rational::parse("123456789012345678901234567890123456789012").unwrap_err(),
            ParseError::OutOfRange
        );
        // One digit past the budget is rejected before any arithmetic.
        assert_eq!(
            Rational::parse(&"9".repeat(MAX_SIGNIFICANT_DIGITS + 1)).unwrap_err(),
            ParseError::TooManySignificantDigits
        );
        // A full-budget literal is a range error instead, not a syntax error.
        assert_eq!(
            Rational::parse(&"9".repeat(MAX_SIGNIFICANT_DIGITS)).unwrap_err(),
            ParseError::OutOfRange
        );
    }

    #[test]
    fn from_str_matches_parse() {
        let parsed: Rational = "3.25".parse().unwrap();
        assert_eq!(parsed, ratio(13, 4));
        assert!("nope".parse::<Rational>().is_err());
    }
}
