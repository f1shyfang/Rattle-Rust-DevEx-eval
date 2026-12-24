//! Quantities: an exact coefficient with a unit.
//!
//! A [`Quantity`] pairs an exact rational coefficient with a [`Unit`] product of
//! admitted units. The coefficient is measured in the unit it carries, so `1 km`
//! stores `1` with `{km: 1}` rather than `1000` with `{m: 1}`. Scale factors are
//! only materialised where the two have to meet, which keeps rendering exact and
//! range-checked in one place each:
//!
//! - a unit whose dimension vector is zero is folded into the coefficient as
//!   soon as it is built, so `1 m / 1 cm` becomes the plain number `100` and no
//!   quantity ever carries a dimensionless unit;
//! - a conversion multiplies the source out to base units and divides by the
//!   target, so `1 m/s to km/h` is `18/5` in `km/h` and both steps are checked.
//!
//! `+` and `-` reconcile their operands exactly: the same unit adds directly, and
//! two units of the same dimension are matched by the ratio of their scale
//! factors, so `1 m + 1 cm` is `1.01 m` in the left display unit. Different
//! dimensions stay [`QuantityError::IncompatibleUnits`], as does the one narrow,
//! pinned zero exception described on [`Quantity::checked_add`]. Conversion
//! always checks dimensions first, even when the target is zero.
//!
//! A quantity also carries the factors a conversion target asked for, as
//! [`Written`]. That is display state beside the calculation: it changes neither
//! the coefficient nor the unit, it is set only by a conversion
//! ([`Quantity::with_written`]), and every arithmetic result drops it. It is what
//! makes `1 m to h/h` name `h / h` while the dimension is still `unitless`, and
//! what keeps `1 m^2 to cm*cm` at `10000 cm cm`.

use core::fmt;

use crate::format::{format, FormatMode};
use crate::rational::{Rational, RationalError};
use crate::unit::{format_unit, format_written, Unit, UnitError, UnitId, Written};

/// Errors produced by quantity arithmetic and conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuantityError {
    /// Exact rational arithmetic failed: a division by zero or a value past the
    /// stored bounds.
    Arithmetic(RationalError),
    /// A unit exponent went past [`crate::unit::MAX_UNIT_EXPONENT`].
    UnitExponentOutOfRange,
    /// The units of the operands are not identical, where they must be.
    IncompatibleUnits,
}

impl From<RationalError> for QuantityError {
    fn from(error: RationalError) -> Self {
        QuantityError::Arithmetic(error)
    }
}

impl From<UnitError> for QuantityError {
    fn from(error: UnitError) -> Self {
        match error {
            UnitError::ExponentOutOfRange => QuantityError::UnitExponentOutOfRange,
            UnitError::OutOfRange => QuantityError::Arithmetic(RationalError::OutOfRange),
        }
    }
}

impl fmt::Display for QuantityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QuantityError::Arithmetic(error) => error.fmt(f),
            QuantityError::UnitExponentOutOfRange => {
                f.write_str("a unit exponent is outside the supported range")
            }
            QuantityError::IncompatibleUnits => f.write_str("the units are not compatible"),
        }
    }
}

impl std::error::Error for QuantityError {}

/// An exact coefficient with the unit it is measured in.
///
/// The unit has nonzero dimension whenever it has exponents at all: any unit
/// whose dimension cancels is folded into the coefficient when the quantity is
/// built, which is what makes `1 m / 1 cm` equal to `100` rather than to `1` of
/// a scaled unit. A conversion target may still be dimensionless, because the
/// factors it wrote are kept beside the folded coefficient for the display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quantity {
    value: Rational,
    unit: Unit,
    written: Written,
}

impl Quantity {
    /// A plain number, with no unit.
    pub fn number(value: Rational) -> Quantity {
        Quantity {
            value,
            unit: Unit::NONE,
            written: Written::NONE,
        }
    }

    /// `value` measured in `unit`, with a dimensionless unit folded into the
    /// coefficient.
    pub fn new(value: Rational, unit: Unit) -> Result<Quantity, QuantityError> {
        Quantity::normalized(value, unit, Written::NONE)
    }

    /// The quantity `1 id`, such as `1 m`.
    pub fn from_unit(id: UnitId) -> Quantity {
        Quantity {
            value: Rational::ONE,
            unit: Unit::single(id),
            written: Written::NONE,
        }
    }

    /// The exact coefficient, measured in [`Quantity::unit`].
    pub fn value(self) -> Rational {
        self.value
    }

    /// The unit the coefficient is measured in.
    pub fn unit(self) -> Unit {
        self.unit
    }

    /// The same quantity, displaying the factors a conversion target wrote.
    ///
    /// This is display state only, which is why it never fails: the coefficient,
    /// the dimension and the scale are untouched, so a target written as
    /// `cm^0*m` converts exactly like `m` and renders with the factor it named,
    /// while `h/h` converts exactly like `1` and is still named `h / h`. The
    /// factors keep their written order, their repeats and their spellings, which
    /// is what [`Written`] stores.
    pub fn with_written(self, written: Written) -> Quantity {
        Quantity {
            value: self.value,
            unit: self.unit,
            written,
        }
    }

    /// The factors the conversion target that produced this quantity wrote, or
    /// [`Written::NONE`] when it came from an ordinary calculation.
    pub fn written(self) -> Written {
        self.written
    }

    /// The unit as a display writes it, without the coefficient's agreement.
    ///
    /// The factors a conversion target asked for come first, in written order,
    /// when there are any; otherwise the canonical symbols of the unit, in table
    /// order. An empty text means the value renders as a plain number.
    pub fn display_unit(self) -> String {
        if self.written.is_empty() {
            format_unit(self.unit, false)
        } else {
            format_written(self.written, false)
        }
    }

    /// Whether the coefficient is exactly zero.
    pub fn is_zero(self) -> bool {
        self.value.is_zero()
    }

    /// Whether the quantity carries no unit.
    pub fn is_dimensionless(self) -> bool {
        self.unit.is_empty()
    }

    /// Negate the coefficient, keeping the unit. Negation cannot fail, since the
    /// rational core's magnitude bound is symmetric.
    pub fn negated(self) -> Quantity {
        Quantity {
            value: -self.value,
            unit: self.unit,
            written: self.written,
        }
    }

    /// Exact addition, converted into the left operand's unit.
    ///
    /// The unit of the result is always the left operand's, and the right operand
    /// is measured in it exactly: the same unit adds directly, so `1 m + 2 m` is
    /// `3 m`, and two units of the same dimension are matched by the ratio of
    /// their scale factors, so `1 m + 100 cm` is `2 m` and `1 m + 1 cm` is
    /// `1.01 m`. Only different dimensions are
    /// [`QuantityError::IncompatibleUnits`]: `1 m + 1 s` and `2 m + 3` have no
    /// common unit to convert into.
    ///
    /// # Pinned zero exception
    ///
    /// A zero *right* operand is absorbed whatever its unit, and the left operand
    /// is returned unchanged, display included: `1 m + 0` and `1 m + 0 s` are
    /// both `1 m`. Nothing else is exempt. A zero left operand with a different
    /// unit is still incompatible (`0 + 1 m` fails), the rule covers `+` and `-`
    /// only (so `1 m * 0` is plain arithmetic, namely `0 m`), and it never
    /// applies to a conversion target, which is always dimension-checked.
    pub fn checked_add(self, rhs: Quantity) -> Result<Quantity, QuantityError> {
        if rhs.value.is_zero() {
            return Ok(self);
        }
        let value = self.value.checked_add(self.value_in(rhs)?)?;
        Ok(Quantity {
            value,
            unit: self.unit,
            written: self.written,
        })
    }

    /// Exact subtraction, with the same unit rules and the same pinned zero
    /// exception as [`Quantity::checked_add`]: `1 m - 1 cm` is `0.99 m` and
    /// `1 m - 0` is `1 m`, while `0 - 1 m` is
    /// [`QuantityError::IncompatibleUnits`].
    pub fn checked_sub(self, rhs: Quantity) -> Result<Quantity, QuantityError> {
        if rhs.value.is_zero() {
            return Ok(self);
        }
        let value = self.value.checked_sub(self.value_in(rhs)?)?;
        Ok(Quantity {
            value,
            unit: self.unit,
            written: self.written,
        })
    }

    /// `rhs`'s coefficient measured in this quantity's unit.
    ///
    /// The exact ratio of the two scale factors is all a same-dimension
    /// conversion of a coefficient needs, so `1 cm` is `1/100` of a metre; the
    /// dimensions are compared first, and a different dimension is
    /// [`QuantityError::IncompatibleUnits`].
    fn value_in(self, rhs: Quantity) -> Result<Rational, QuantityError> {
        if self.unit == rhs.unit {
            return Ok(rhs.value);
        }
        if self.unit.dimension() != rhs.unit.dimension() {
            return Err(QuantityError::IncompatibleUnits);
        }
        let scale = rhs.unit.scale()?.checked_div(self.unit.scale()?)?;
        Ok(rhs.value.checked_mul(scale)?)
    }

    /// Exact multiplication: coefficients multiply and units combine.
    ///
    /// A combination whose dimension cancels is folded into the coefficient, so
    /// `1 m / 1 cm` and `1 km / 1 mm` come out as plain numbers.
    pub fn checked_mul(self, rhs: Quantity) -> Result<Quantity, QuantityError> {
        let value = self.value.checked_mul(rhs.value)?;
        let unit = self.unit.checked_mul(rhs.unit)?;
        Quantity::normalized(value, unit, Written::NONE)
    }

    /// Exact division: coefficients divide and units combine. Dividing by zero is
    /// [`QuantityError::Arithmetic`] with [`RationalError::DivideByZero`].
    pub fn checked_div(self, rhs: Quantity) -> Result<Quantity, QuantityError> {
        let value = self.value.checked_div(rhs.value)?;
        let unit = self.unit.checked_div(rhs.unit)?;
        Quantity::normalized(value, unit, Written::NONE)
    }

    /// Raise to an integer power within the rational core's cap: the coefficient
    /// is powered and every unit exponent is multiplied by the exponent.
    ///
    /// The core refuses a zero coefficient raised to the power zero, so `(0 m)^0`
    /// is [`QuantityError::Arithmetic`] with
    /// [`RationalError::ZeroToThePowerOfZero`], exactly like the plain `0^0`. A
    /// unit suffix is not that case: it powers the unit factor `1 m`, whose
    /// coefficient is one, so `1 m^0` is still the plain number `1` and
    /// `0 m^0` is the plain number `0`, because the zero there multiplies the
    /// powered unit rather than being powered itself.
    pub fn checked_pow(self, exponent: i32) -> Result<Quantity, QuantityError> {
        let value = self.value.checked_pow(exponent)?;
        let unit = self.unit.checked_pow(exponent)?;
        Quantity::normalized(value, unit, Written::NONE)
    }

    /// Convert to the unit of `target`, which may itself be a multiple such as
    /// `2 cm`.
    ///
    /// The dimensions are compared first, so a zero target does not bypass the
    /// check: `1 m to 0` is [`QuantityError::IncompatibleUnits`] because a plain
    /// `0` is dimensionless, and only `1 m to 0 m` reaches the division, which
    /// is then [`RationalError::DivideByZero`]. The result keeps the target's
    /// unit and the factors the target wrote, which is what a conversion is for.
    pub fn convert_to(self, target: Quantity) -> Result<Quantity, QuantityError> {
        if self.unit.dimension() != target.unit.dimension() {
            return Err(QuantityError::IncompatibleUnits);
        }
        if target.value.is_zero() {
            return Err(QuantityError::Arithmetic(RationalError::DivideByZero));
        }
        let source = self.value.checked_mul(self.unit.scale()?)?;
        let target_base = target.value.checked_mul(target.unit.scale()?)?;
        let value = source.checked_div(target_base)?;
        Quantity::normalized(value, target.unit, target.written)
    }

    /// Fold a dimensionless unit into the coefficient.
    ///
    /// The written factors survive the fold, because they describe how the value
    /// was asked to be displayed and not what it is: `1 m to h/h` fails on the
    /// dimensions and names `h / h`, and a dimensionless target that does convert
    /// keeps its factors too.
    fn normalized(
        value: Rational,
        unit: Unit,
        written: Written,
    ) -> Result<Quantity, QuantityError> {
        if unit.is_dimensionless() {
            let scale = unit.scale()?;
            return Ok(Quantity {
                value: value.checked_mul(scale)?,
                unit: Unit::NONE,
                written,
            });
        }
        Ok(Quantity {
            value,
            unit,
            written,
        })
    }
}

/// Render a quantity in the requested number mode: the exact coefficient, then
/// the unit when it has one.
///
/// The unit does not depend on the mode, so the display keeps both the unit and
/// the exact amount: `3.6 km / h`, `10000 cm^2`, `1 m`, and a bare `100` for a
/// dimensionless result. A conversion result shows the factors its target wrote,
/// in written order (`10000 cm cm`), and the inch is written out with the
/// coefficient's agreement, which is how `1 inch` differs from `2 inches`.
/// [`FormatMode::Auto`] is the rational core's
/// [`format_auto`](crate::format::format_auto), with that stage's exact decimals
/// and ten-place approximations;
/// [`FormatMode::Fraction`] is its [`crate::format::format_fraction`], the
/// reduced `num/den`. Only the rendering changes: the coefficient is never
/// rounded, rescaled or converted, so `1/3 kg` in fraction mode is `1/3 kg` and
/// the same quantity in the default mode is `approx. 0.3333333333 kg`.
pub fn format_quantity_with(quantity: &Quantity, mode: FormatMode) -> String {
    let number = format(&quantity.value(), mode);
    // Agreement is the coefficient's: a written-out name is singular at exactly
    // one, which is the only place it can be observed.
    let plural = quantity.value() != Rational::ONE;
    let unit = if quantity.written.is_empty() {
        format_unit(quantity.unit, plural)
    } else {
        format_written(quantity.written, plural)
    };
    if unit.is_empty() {
        number
    } else {
        format!("{number} {unit}")
    }
}

/// Render a quantity in the default number mode, [`FormatMode::Auto`].
pub fn format_quantity(quantity: &Quantity) -> String {
    format_quantity_with(quantity, FormatMode::Auto)
}

impl fmt::Display for Quantity {
    /// Default rendering, identical to [`format_quantity`].
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&format_quantity(self))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unit::WrittenFactor;

    fn ratio(num: i128, den: i128) -> Rational {
        Rational::new(num, den).expect("valid rational")
    }

    fn unit(name: &str) -> Unit {
        Unit::single(UnitId::resolve(name).expect("admitted unit"))
    }

    fn quantity(value: Rational, name: &str) -> Quantity {
        Quantity::new(value, unit(name)).expect("unit is in range")
    }

    #[test]
    fn dimensionless_units_are_folded_into_the_coefficient() {
        let metre = Quantity::from_unit(UnitId::resolve("m").unwrap());
        let centimetre = Quantity::from_unit(UnitId::resolve("cm").unwrap());
        let quotient = metre.checked_div(centimetre).unwrap();
        assert_eq!(quotient, Quantity::number(ratio(100, 1)));
        assert!(quotient.is_dimensionless());
        assert_eq!(format_quantity(&quotient), "100");
        // The same cancellation with a coefficient.
        let scaled = quantity(ratio(1, 2), "km")
            .checked_div(Quantity::from_unit(UnitId::resolve("mm").unwrap()))
            .unwrap();
        assert_eq!(scaled, Quantity::number(ratio(500_000, 1)));
    }

    #[test]
    fn addition_keeps_the_left_display_and_converts_the_right_operand() {
        let metre = Quantity::from_unit(UnitId::resolve("m").unwrap());
        let sum = metre
            .checked_add(quantity(ratio(2, 1), "m"))
            .expect("same unit");
        assert_eq!(format_quantity(&sum), "3 m");
        // Same dimension, different unit: the right operand is measured in the
        // left one exactly, and the left display is what the result keeps.
        assert_eq!(
            format_quantity(
                &metre
                    .checked_add(quantity(ratio(1, 1), "cm"))
                    .expect("compatible units")
            ),
            "1.01 m"
        );
        assert_eq!(
            format_quantity(
                &metre
                    .checked_add(quantity(ratio(100, 1), "cm"))
                    .expect("compatible units")
            ),
            "2 m"
        );
        assert_eq!(
            format_quantity(
                &metre
                    .checked_sub(quantity(ratio(1, 1), "cm"))
                    .expect("compatible units")
            ),
            "0.99 m"
        );
        // The conversion is exact in the other direction too.
        let centimetre = Quantity::from_unit(UnitId::resolve("cm").unwrap());
        assert_eq!(
            format_quantity(
                &centimetre
                    .checked_add(quantity(ratio(1, 1), "m"))
                    .expect("compatible units")
            ),
            "101 cm"
        );
        // A different dimension has no common unit to convert into.
        assert_eq!(
            metre.checked_add(Quantity::from_unit(UnitId::resolve("s").unwrap())),
            Err(QuantityError::IncompatibleUnits)
        );
        assert_eq!(
            metre.checked_add(Quantity::number(Rational::ONE)),
            Err(QuantityError::IncompatibleUnits)
        );
        // The pinned zero exception, in both orders.
        assert_eq!(
            format_quantity(&metre.checked_add(Quantity::number(Rational::ZERO)).unwrap()),
            "1 m"
        );
        assert_eq!(
            format_quantity(&metre.checked_sub(Quantity::number(Rational::ZERO)).unwrap()),
            "1 m"
        );
        assert_eq!(
            Quantity::number(Rational::ZERO).checked_add(metre),
            Err(QuantityError::IncompatibleUnits)
        );
        assert_eq!(
            Quantity::number(Rational::ZERO).checked_sub(metre),
            Err(QuantityError::IncompatibleUnits)
        );
        // The exception looks at the right operand's value, not its unit.
        assert_eq!(
            format_quantity(&metre.checked_add(quantity(ratio(0, 1), "s")).unwrap()),
            "1 m"
        );
    }

    #[test]
    fn conversion_is_exact_and_keeps_the_target_unit() {
        let metre = Quantity::from_unit(UnitId::resolve("m").unwrap());
        let centimetre = Quantity::from_unit(UnitId::resolve("cm").unwrap());
        let converted = metre.convert_to(centimetre).unwrap();
        assert_eq!(converted, quantity(ratio(100, 1), "cm"));
        assert_eq!(format_quantity(&converted), "100 cm");
        let foot = Quantity::from_unit(UnitId::resolve("ft").unwrap());
        let inch = Quantity::from_unit(UnitId::resolve("in").unwrap());
        assert_eq!(foot.convert_to(inch).unwrap(), quantity(ratio(12, 1), "in"));
        // A zero coefficient survives a conversion and takes the target's unit.
        let zero = quantity(ratio(0, 1), "m").convert_to(centimetre).unwrap();
        assert_eq!(format_quantity(&zero), "0 cm");
    }

    #[test]
    fn a_conversion_carries_the_display_its_target_asked_for() {
        let centimetre = UnitId::resolve("cm").unwrap();
        let square = Unit::single(centimetre).checked_pow(2).unwrap();
        let mut written = Written::NONE;
        for _ in 0..2 {
            written.push(WrittenFactor {
                unit: centimetre,
                spelling: "cm",
                exponent: 1,
            });
        }
        let target = Quantity::new(Rational::ONE, square)
            .expect("unit is in range")
            .with_written(written);
        let square_metres = Unit::single(UnitId::resolve("m").unwrap())
            .checked_pow(2)
            .unwrap();
        let converted = Quantity::new(Rational::ONE, square_metres)
            .expect("unit is in range")
            .convert_to(target)
            .expect("compatible units");
        // The calculation is the canonical one: 1 m^2 is 10000 cm^2 exactly.
        assert_eq!(converted.value(), ratio(10_000, 1));
        assert_eq!(converted.unit(), square);
        assert_eq!(converted.unit().to_string(), "cm^2");
        // Only the display is the two factors the target wrote.
        assert_eq!(converted.written(), written);
        assert_eq!(format_quantity(&converted), "10000 cm cm");
        // An ordinary quantity carries no written form at all.
        assert!(Quantity::from_unit(centimetre).written().is_empty());
        assert_eq!(
            Quantity::from_unit(centimetre).with_written(Written::NONE),
            Quantity::from_unit(centimetre)
        );
    }

    #[test]
    fn conversion_checks_dimensions_before_the_zero_target() {
        let metre = Quantity::from_unit(UnitId::resolve("m").unwrap());
        assert_eq!(
            metre.convert_to(Quantity::number(Rational::ZERO)),
            Err(QuantityError::IncompatibleUnits)
        );
        assert_eq!(
            metre.convert_to(quantity(ratio(0, 1), "m")),
            Err(QuantityError::Arithmetic(RationalError::DivideByZero))
        );
        assert_eq!(
            metre.convert_to(quantity(ratio(0, 1), "s")),
            Err(QuantityError::IncompatibleUnits)
        );
    }

    #[test]
    fn powers_and_products_bound_every_exponent() {
        let metre = Quantity::from_unit(UnitId::resolve("m").unwrap());
        assert_eq!(format_quantity(&metre.checked_pow(2).unwrap()), "1 m^2");
        assert_eq!(
            metre.checked_pow(0).unwrap(),
            Quantity::number(Rational::ONE)
        );
        assert_eq!(
            metre.checked_pow(33),
            Err(QuantityError::Arithmetic(RationalError::ExponentOutOfRange))
        );
        assert_eq!(
            metre.checked_pow(32).unwrap().checked_mul(metre),
            Err(QuantityError::UnitExponentOutOfRange)
        );
        assert_eq!(
            metre.checked_div(Quantity::number(Rational::ZERO)),
            Err(QuantityError::Arithmetic(RationalError::DivideByZero))
        );
    }

    #[test]
    fn a_zero_coefficient_powered_to_zero_is_refused() {
        let zero_metre = quantity(ratio(0, 1), "m");
        assert_eq!(
            zero_metre.checked_pow(0),
            Err(QuantityError::Arithmetic(
                RationalError::ZeroToThePowerOfZero
            ))
        );
        // A unit factor still powers to zero, because its coefficient is one and
        // the zero coefficient of `0 m^0` multiplies the powered unit instead of
        // being powered itself.
        let metre = Quantity::from_unit(UnitId::resolve("m").unwrap());
        assert_eq!(
            metre.checked_pow(0).unwrap(),
            Quantity::number(Rational::ONE)
        );
    }

    #[test]
    fn fraction_mode_keeps_the_unit_and_the_amount() {
        let third_kg = quantity(ratio(1, 3), "kg");
        assert_eq!(format_quantity(&third_kg), "approx. 0.3333333333 kg");
        assert_eq!(
            format_quantity_with(&third_kg, FormatMode::Fraction),
            "1/3 kg"
        );
        assert_eq!(
            format_quantity_with(&quantity(ratio(-7, 3), "m"), FormatMode::Auto),
            "approx. -2.3333333333 m"
        );
        assert_eq!(
            format_quantity_with(&quantity(ratio(-7, 3), "m"), FormatMode::Fraction),
            "-7/3 m"
        );
        // Whole values and dimensionless results keep the fraction's plain form.
        assert_eq!(
            format_quantity_with(&quantity(ratio(2, 1), "m"), FormatMode::Fraction),
            "2 m"
        );
        assert_eq!(
            format_quantity_with(&Quantity::number(ratio(1, 3)), FormatMode::Fraction),
            "1/3"
        );
        // The mode is presentation only: the stored quantity is unchanged.
        assert_eq!(third_kg.value(), ratio(1, 3));
        assert_eq!(third_kg.unit().to_string(), "kg");
    }
}
