//! Bounded unit layer: dimension vectors and exact scale factors.
//!
//! Only the eleven units the quantity stage admits are modelled: the lengths
//! `m`, `cm`, `km`, `mm`, `in` and `ft`, the masses `g` and `kg`, and the times
//! `s`, `min` and `h`. Each one has an exact [`Rational`] scale factor relative
//! to the base units metre, gram and second, and a [`Dimension`] vector over
//! (length, mass, time). Two of those factors are historical: the inch is
//! `127/5000` m and the foot is `381/1250` m.
//!
//! A [`Unit`] is a product of admitted units with integer exponents, so `km/h`
//! is `{km: 1, h: -1}` and `m^2` is `{m: 2}`. Exponents are bounded by
//! [`MAX_UNIT_EXPONENT`] (32) at every combination, and scale factors are
//! multiplied with the checked exact arithmetic of the rational core, so an
//! oversized unit such as `km^7` (10^21 m^7) reports [`UnitError::OutOfRange`]
//! instead of being approximated. Nothing here uses floating point.
//!
//! Names are matched exactly against the admitted spellings, so `Km` and `mile`
//! are unknown units rather than case-folded or prefix-matched ones. A rendered
//! unit uses the canonical symbol of each factor, so `1 metre` and `1 metres` both
//! display as `1 m`; the one exception is the inch, which is written out as `inch`
//! at a coefficient of exactly `+1` and as `inches` otherwise.
//!
//! A conversion target is displayed from the factors it wrote rather than from the
//! exponents they fold into, so [`Written`] keeps them in written order with their
//! repeats and their spellings: `1 m to h/h` names `h / h`, `1 s to m*m` names
//! `m m`, and `1 m to hrs` names `hrs` although the dimension is still the
//! second's.

use core::fmt;

use crate::rational::Rational;

/// Number of admitted units.
pub const UNIT_COUNT: usize = 11;

/// Number of tracked dimensions: length, mass and time.
pub const DIMENSION_COUNT: usize = 3;

/// Largest magnitude of a single unit exponent, and of a dimension component.
///
/// The cap is the rational core's power cap, [`crate::rational::MAX_POW_EXPONENT`],
/// so a unit exponent and a numeric exponent cannot drift apart. Rejecting an
/// exponent here is what keeps every dimension component and every scale factor
/// inside the stored bounds: `11 * 32` bounds a component and `32` bounds an
/// exponent reached from a single unit.
pub const MAX_UNIT_EXPONENT: i32 = 32;

/// Errors produced by the unit layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitError {
    /// A unit exponent went past [`MAX_UNIT_EXPONENT`].
    ExponentOutOfRange,
    /// An exact scale factor does not fit the stored bounds.
    OutOfRange,
}

impl fmt::Display for UnitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UnitError::ExponentOutOfRange => {
                write!(f, "unit exponent is outside +/-{MAX_UNIT_EXPONENT}")
            }
            UnitError::OutOfRange => f.write_str("unit scale factor is out of the supported range"),
        }
    }
}

impl std::error::Error for UnitError {}

/// A dimension vector over (length, mass, time).
///
/// Components are exact integers; the vector of a dimensionless value is
/// [`Dimension::NONE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dimension {
    exponents: [i32; DIMENSION_COUNT],
}

impl Dimension {
    /// The dimensionless vector `(0, 0, 0)`.
    pub const NONE: Dimension = Dimension {
        exponents: [0; DIMENSION_COUNT],
    };

    /// The length dimension `(1, 0, 0)`, the dimension of a metre.
    pub const LENGTH: Dimension = Dimension {
        exponents: [1, 0, 0],
    };

    /// The mass dimension `(0, 1, 0)`, the dimension of a gram.
    pub const MASS: Dimension = Dimension {
        exponents: [0, 1, 0],
    };

    /// The time dimension `(0, 0, 1)`, the dimension of a second.
    pub const TIME: Dimension = Dimension {
        exponents: [0, 0, 1],
    };

    /// The exponent of one dimension component: 0 is length, 1 is mass, 2 is
    /// time. `None` for an out-of-range index.
    pub fn exponent(self, index: usize) -> Option<i32> {
        self.exponents.get(index).copied()
    }

    /// Whether every component is zero.
    pub fn is_dimensionless(self) -> bool {
        self == Dimension::NONE
    }
}

impl fmt::Display for Dimension {
    /// The vector in the base units it is measured against, such as `m / s^2`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let symbols = ["m", "g", "s"];
        let mut written = 0usize;
        for (exponent, symbol) in self.exponents.iter().zip(symbols.iter()) {
            if *exponent == 0 {
                continue;
            }
            if written > 0 {
                f.write_str(" ")?;
            }
            write_term(f, symbol, *exponent)?;
            written += 1;
        }
        if written == 0 {
            f.write_str("dimensionless")?;
        }
        Ok(())
    }
}

/// One admitted unit: its canonical symbol, its full name, dimension, exact
/// scale factor and every accepted spelling.
#[derive(Clone, Copy, Debug)]
pub struct UnitDef {
    /// Canonical symbol, used whenever the unit is rendered.
    pub symbol: &'static str,
    /// Singular full name, used by the base-dimension text of a diagnostic
    /// (`meter`, `kilogram`, `second`) and by the written-out display of a unit
    /// that has one (`inch`).
    pub name: &'static str,
    /// Plural of the full name, for the units a display writes out instead of
    /// showing their symbol. The inch is the one such unit: it renders as `inch`
    /// at a coefficient of exactly `+1` and as `inches` otherwise. `None` means
    /// the unit always displays its canonical symbol.
    pub plural: Option<&'static str>,
    /// Dimension of one of this unit.
    pub dimension: Dimension,
    /// Size of one of this unit in base units, exact.
    pub scale: Rational,
    /// Every admitted spelling, canonical symbol first.
    pub spellings: &'static [&'static str],
}

/// Build the table entry for one unit.
///
/// Written as a macro so that the scale factor is spelled as a reduced pair next
/// to its comment; [`tests::table_scales_match_the_checked_constructor`] pins
/// every entry against [`Rational::new`].
macro_rules! unit {
    ($symbol:literal, $name:literal, $plural:expr, $dimension:expr, $num:literal, $den:literal, $spellings:expr) => {
        UnitDef {
            symbol: $symbol,
            name: $name,
            plural: $plural,
            dimension: $dimension,
            scale: Rational::from_reduced_parts($num, $den),
            spellings: $spellings,
        }
    };
}

/// The admitted units, in the order their names are rendered.
///
/// Base units are the metre, the gram and the second, so `m`, `g` and `s` have
/// scale 1. Lengths: `cm = 1/100`, `km = 1000`, `mm = 1/1000`, `in = 127/5000`
/// and `ft = 381/1250`. Masses: `kg = 1000`. Times: `min = 60` and `h = 3600`.
pub const UNITS: [UnitDef; UNIT_COUNT] = [
    unit!(
        "m",
        "meter",
        None,
        Dimension::LENGTH,
        1,
        1,
        &["m", "meter", "meters", "metre", "metres"]
    ),
    unit!(
        "cm",
        "centimeter",
        None,
        Dimension::LENGTH,
        1,
        100,
        &[
            "cm",
            "centimeter",
            "centimeters",
            "centimetre",
            "centimetres"
        ]
    ),
    unit!(
        "km",
        "kilometer",
        None,
        Dimension::LENGTH,
        1000,
        1,
        &["km", "kilometer", "kilometers", "kilometre", "kilometres"]
    ),
    unit!(
        "mm",
        "millimeter",
        None,
        Dimension::LENGTH,
        1,
        1000,
        &[
            "mm",
            "millimeter",
            "millimeters",
            "millimetre",
            "millimetres"
        ]
    ),
    // 0.0254 m exactly.
    unit!(
        "in",
        "inch",
        Some("inches"),
        Dimension::LENGTH,
        127,
        5000,
        &["in", "inch", "inches"]
    ),
    // 0.3048 m exactly.
    unit!(
        "ft",
        "foot",
        None,
        Dimension::LENGTH,
        381,
        1250,
        &["ft", "foot", "feet"]
    ),
    unit!(
        "g",
        "gram",
        None,
        Dimension::MASS,
        1,
        1,
        &["g", "gram", "grams", "gramme", "grammes"]
    ),
    unit!(
        "kg",
        "kilogram",
        None,
        Dimension::MASS,
        1000,
        1,
        &["kg", "kilogram", "kilograms", "kilogramme", "kilogrammes"]
    ),
    unit!(
        "s",
        "second",
        None,
        Dimension::TIME,
        1,
        1,
        &["s", "sec", "secs", "second", "seconds"]
    ),
    unit!(
        "min",
        "minute",
        None,
        Dimension::TIME,
        60,
        1,
        &["min", "mins", "minute", "minutes"]
    ),
    unit!(
        "h",
        "hour",
        None,
        Dimension::TIME,
        3600,
        1,
        &["h", "hr", "hrs", "hour", "hours"]
    ),
];

/// Index of an admitted unit in [`UNITS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitId(u8);

impl UnitId {
    /// The id of the unit at `index`, or `None` past the table.
    pub fn from_index(index: usize) -> Option<UnitId> {
        let index = u8::try_from(index).ok()?;
        if usize::from(index) < UNIT_COUNT {
            Some(UnitId(index))
        } else {
            None
        }
    }

    /// Resolve an admitted spelling, exactly and case-sensitively.
    pub fn resolve(name: &str) -> Option<UnitId> {
        for (index, def) in UNITS.iter().enumerate() {
            if def.spellings.contains(&name) {
                return UnitId::from_index(index);
            }
        }
        None
    }

    /// The table index of this unit.
    pub fn index(self) -> usize {
        usize::from(self.0)
    }

    /// The table entry of this unit.
    pub fn definition(self) -> &'static UnitDef {
        // The table index is checked by `from_index`, so the lookup is total.
        UNITS.get(self.index()).unwrap_or(&UNITS[0])
    }

    /// The canonical symbol of this unit.
    pub fn symbol(self) -> &'static str {
        self.definition().symbol
    }

    /// The spelling of this unit that `name` spells, if any.
    ///
    /// The table's spelling is returned rather than the caller's text, so a
    /// display can keep the alias a target asked for without borrowing the input:
    /// `hrs` and `hour` both resolve to the hour, and each keeps its own text.
    pub fn spelling(self, name: &str) -> Option<&'static str> {
        self.definition()
            .spellings
            .iter()
            .copied()
            .find(|spelling| *spelling == name)
    }

    /// The unit expression that is this unit to the first power.
    pub fn unit(self) -> Unit {
        let mut exponents = [0i32; UNIT_COUNT];
        if let Some(slot) = exponents.get_mut(self.index()) {
            *slot = 1;
        }
        Unit { exponents }
    }
}

impl fmt::Display for UnitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.symbol())
    }
}

/// Largest number of factors a conversion target may keep for its display.
///
/// The bound is on the written form, not on any measurement: the display keeps one
/// entry per written factor, and a quantity has to stay copyable. A target that
/// writes more factors than this keeps no written form at all -- it displays its
/// canonical unit, exactly as one that is not a product of factors does -- so no
/// display is ever a partial or reordered account of what was asked for.
pub const MAX_WRITTEN_FACTORS: usize = 16;

/// One factor of a unit as a conversion target wrote it.
///
/// The spelling is the admitted one the input used, so a requested alias
/// survives: the target of `1 m to hrs` names `hrs`, not `h`. The exponent is
/// what was written after the factor, and `0` is a factor written at exponent
/// zero, which is part of the display and nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrittenFactor {
    /// The admitted unit the factor names.
    pub unit: UnitId,
    /// The spelling the input used, one of [`UnitDef::spellings`].
    pub spelling: &'static str,
    /// The exponent written after the factor.
    pub exponent: i32,
}

/// One factor in the packed form a [`Written`] keeps: the unit and the spelling
/// by table index, and the exponent, which the written cap already bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PackedFactor {
    unit: u8,
    spelling: u8,
    exponent: i8,
}

/// The factors a conversion target wrote, in written order.
///
/// A [`Unit`] merges repeated factors and renders them in table order, which is
/// what an ordinary result wants. A conversion target is not that: it is what the
/// input asked for, so its factors keep their written order and their repeats.
/// `1 m to h/h` names `h / h`, `1 s to m*m` names `m m`, and a successful
/// `1 m^2 to cm*cm` renders `10000 cm cm`, while the base dimension those factors
/// fold into is quoted separately and canonically (`meter^2`, `unitless`).
///
/// Nothing here reaches the calculation: a [`Written`] is display state, it is
/// recorded only where a target is compiled, and every arithmetic combination
/// starts again from [`Written::NONE`]. It travels with the quantity so that a
/// conversion's result, and the units a failure names, can both be rendered as
/// they were asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Written {
    factors: [Option<PackedFactor>; MAX_WRITTEN_FACTORS],
    len: u8,
}

impl Written {
    /// No factor was written.
    pub const NONE: Written = Written {
        factors: [None; MAX_WRITTEN_FACTORS],
        len: 0,
    };

    /// Whether no factor was written.
    pub fn is_empty(self) -> bool {
        self.len == 0
    }

    /// How many factors were written.
    pub fn len(self) -> usize {
        usize::from(self.len)
    }

    /// Record one written factor, keeping its spelling by table index.
    ///
    /// Returns `false` and records nothing once [`MAX_WRITTEN_FACTORS`] factors
    /// are written, which is the bound [`Written::from_factors`] turns into "no
    /// written form".
    pub fn push(&mut self, factor: WrittenFactor) -> bool {
        let Some(slot) = self.factors.get_mut(usize::from(self.len)) else {
            return false;
        };
        let spelling = factor
            .unit
            .definition()
            .spellings
            .iter()
            .position(|spelling| *spelling == factor.spelling)
            .unwrap_or(0);
        *slot = Some(PackedFactor {
            unit: factor.unit.index() as u8,
            spelling: spelling as u8,
            exponent: i8::try_from(factor.exponent).unwrap_or(0),
        });
        self.len += 1;
        true
    }

    /// A display made of `factors`, in the order given.
    ///
    /// A caller that writes more factors than [`MAX_WRITTEN_FACTORS`] gets
    /// [`Written::NONE`] back, which displays the canonical unit instead: the
    /// written form is not named rather than named partially.
    pub fn from_factors(factors: &[WrittenFactor]) -> Written {
        let mut written = Written::NONE;
        for factor in factors {
            if !written.push(*factor) {
                return Written::NONE;
            }
        }
        written
    }

    /// The factors in written order, with the spelling the input used.
    pub fn factors(self) -> impl Iterator<Item = WrittenFactor> + 'static {
        self.factors
            .into_iter()
            .take(self.len())
            .flatten()
            .filter_map(|packed| {
                let unit = UnitId::from_index(usize::from(packed.unit))?;
                let spelling = unit
                    .definition()
                    .spellings
                    .get(usize::from(packed.spelling))
                    .copied()
                    .unwrap_or(unit.symbol());
                Some(WrittenFactor {
                    unit,
                    spelling,
                    exponent: i32::from(packed.exponent),
                })
            })
    }
}

/// A product of admitted units with bounded integer exponents.
///
/// [`Unit::NONE`] is the empty product, the unit of a dimensionless value. The
/// exponent vector is kept in the order of [`UNITS`], and rendering follows that
/// order, so the display of a unit is deterministic. The factors a conversion
/// target wrote are not part of this product: they live beside it, in
/// [`Written`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unit {
    exponents: [i32; UNIT_COUNT],
}

impl Unit {
    /// The empty product: the unit of a plain number.
    pub const NONE: Unit = Unit {
        exponents: [0; UNIT_COUNT],
    };

    /// The unit `id^1`.
    pub fn single(id: UnitId) -> Unit {
        id.unit()
    }

    /// The exponent of `id` in this unit.
    pub fn exponent(self, id: UnitId) -> i32 {
        self.exponents.get(id.index()).copied().unwrap_or(0)
    }

    /// Whether no unit appears at all.
    pub fn is_empty(self) -> bool {
        self.exponents.iter().all(|exponent| *exponent == 0)
    }

    /// The dimension vector, summed over the units in the product.
    pub fn dimension(self) -> Dimension {
        let mut exponents = [0i32; DIMENSION_COUNT];
        for (exponent, def) in self.exponents.iter().zip(UNITS.iter()) {
            if *exponent == 0 {
                continue;
            }
            for (slot, component) in exponents.iter_mut().zip(def.dimension.exponents.iter()) {
                // `|exp| <= 32` and 11 units keep this far inside `i32`.
                *slot += exponent * component;
            }
        }
        Dimension { exponents }
    }

    /// Whether the dimension vector is all zeros.
    pub fn is_dimensionless(self) -> bool {
        self.dimension().is_dimensionless()
    }

    /// The exact scale factor of this unit relative to the base units.
    ///
    /// Every factor is raised with the rational core's checked power, so a unit
    /// whose factor does not fit the stored bounds reports
    /// [`UnitError::OutOfRange`]: `km^7` is 10^21 m^7 and is rejected, while
    /// `mm^6` is 10^-18 m^6 and is accepted.
    pub fn scale(self) -> Result<Rational, UnitError> {
        let mut scale = Rational::ONE;
        for (exponent, def) in self.exponents.iter().zip(UNITS.iter()) {
            if *exponent == 0 {
                continue;
            }
            let factor = def
                .scale
                .checked_pow(*exponent)
                .map_err(|_| UnitError::OutOfRange)?;
            scale = scale
                .checked_mul(factor)
                .map_err(|_| UnitError::OutOfRange)?;
        }
        Ok(scale)
    }

    /// The product of two units, with each exponent bounded.
    pub fn checked_mul(self, rhs: Unit) -> Result<Unit, UnitError> {
        let mut exponents = [0i32; UNIT_COUNT];
        for (slot, (left, right)) in exponents
            .iter_mut()
            .zip(self.exponents.iter().zip(rhs.exponents.iter()))
        {
            *slot = bounded_exponent(i64::from(*left) + i64::from(*right))?;
        }
        Ok(Unit { exponents })
    }

    /// The quotient of two units, with each exponent bounded.
    pub fn checked_div(self, rhs: Unit) -> Result<Unit, UnitError> {
        let mut exponents = [0i32; UNIT_COUNT];
        for (slot, (left, right)) in exponents
            .iter_mut()
            .zip(self.exponents.iter().zip(rhs.exponents.iter()))
        {
            *slot = bounded_exponent(i64::from(*left) - i64::from(*right))?;
        }
        Ok(Unit { exponents })
    }

    /// This unit raised to an integer power, with each exponent bounded.
    pub fn checked_pow(self, exponent: i32) -> Result<Unit, UnitError> {
        let mut exponents = [0i32; UNIT_COUNT];
        for (slot, current) in exponents.iter_mut().zip(self.exponents.iter()) {
            *slot = bounded_exponent(i64::from(*current) * i64::from(exponent))?;
        }
        Ok(Unit { exponents })
    }
}

/// Reject an exponent whose magnitude exceeds [`MAX_UNIT_EXPONENT`].
fn bounded_exponent(value: i64) -> Result<i32, UnitError> {
    if value.unsigned_abs() > MAX_UNIT_EXPONENT as u64 {
        return Err(UnitError::ExponentOutOfRange);
    }
    i32::try_from(value).map_err(|_| UnitError::ExponentOutOfRange)
}

/// Write one unit term: the symbol alone at exponent 1, otherwise `symbol^exp`.
fn write_term(f: &mut fmt::Formatter<'_>, symbol: &str, exponent: i32) -> fmt::Result {
    f.write_str(symbol)?;
    if exponent == 1 {
        Ok(())
    } else {
        write!(f, "^{exponent}")
    }
}

impl Dimension {
    /// The dimension written in base unit names, such as `meter / second^2`.
    ///
    /// A diagnostic names the base dimension rather than the written unit, so the
    /// names are the canonical base units -- meter, kilogram, second -- and not the
    /// scaled display ones: `km / h` is `meter / second`. The mass base is the
    /// kilogram, which is the name the reference uses even though the table's mass
    /// factors are relative to the gram. A dimensionless vector is `unitless`, and
    /// the structure is the one [`fmt::Display`] uses for a unit, so a component of
    /// `-2` reads `second^2` after the `" / "`.
    pub fn base_name(self) -> String {
        let mut text = String::new();
        let has_positive = self.exponents.iter().any(|exponent| *exponent > 0);
        let has_negative = self.exponents.iter().any(|exponent| *exponent < 0);
        let mut written = 0usize;
        if has_positive {
            for (index, exponent) in self.exponents.iter().enumerate() {
                if *exponent <= 0 {
                    continue;
                }
                if written > 0 {
                    text.push(' ');
                }
                push_term(&mut text, base_name(index), *exponent);
                written += 1;
            }
        }
        if has_negative {
            if has_positive {
                text.push_str(" / ");
            }
            let mut negatives = 0usize;
            for (index, exponent) in self.exponents.iter().enumerate() {
                if *exponent >= 0 {
                    continue;
                }
                if negatives > 0 {
                    text.push(' ');
                }
                let shown = if has_positive { -*exponent } else { *exponent };
                push_term(&mut text, base_name(index), shown);
                negatives += 1;
            }
        }
        if text.is_empty() {
            text.push_str("unitless");
        }
        text
    }
}

/// The full name of the base unit that heads dimension `index`: length, mass,
/// then time.
fn base_name(index: usize) -> &'static str {
    let symbol = match index {
        0 => "m",
        1 => "kg",
        _ => "s",
    };
    UnitId::resolve(symbol).map_or("unit", |id| id.definition().name)
}

/// Write one named term: the name alone at exponent 1, else `name^exp`.
///
/// A diagnostic and a display share it, so `meter / second^2` and `m / s^2` are
/// built the same way.
fn push_term(text: &mut String, name: &str, exponent: i32) {
    text.push_str(name);
    if exponent != 1 {
        text.push('^');
        text.push_str(&exponent.to_string());
    }
}

/// The text a display uses for one factor.
///
/// It is the canonical symbol, except for a unit that is written out: the inch is
/// `inch` at a coefficient of exactly `+1` and `inches` otherwise, which is what
/// `plural` selects.
fn display_name(id: UnitId, plural: bool) -> &'static str {
    let def = id.definition();
    match def.plural {
        Some(many) if plural => many,
        Some(_) => def.name,
        None => def.symbol,
    }
}

/// Render a unit the way a result displays it: canonical symbols in table order.
///
/// The positive exponents come first, separated by one space, then `" / "` and
/// the negated negative exponents. When no exponent is positive the negative ones
/// stay negative in place (`m^-1`) rather than following a bare `1`, so no unit
/// text ever begins with a number. `plural` is the coefficient's agreement, which
/// only a unit with a written-out form observes: `1 inch` and `2 inches`.
pub fn format_unit(unit: Unit, plural: bool) -> String {
    let has_positive = unit.exponents.iter().any(|exponent| *exponent > 0);
    let has_negative = unit.exponents.iter().any(|exponent| *exponent < 0);
    let mut text = String::new();
    if has_positive {
        for (index, exponent) in unit.exponents.iter().enumerate() {
            if *exponent <= 0 {
                continue;
            }
            if !text.is_empty() {
                text.push(' ');
            }
            let name = UnitId::from_index(index).map_or("unit", |id| display_name(id, plural));
            push_term(&mut text, name, *exponent);
        }
    }
    if has_negative {
        if has_positive {
            text.push_str(" / ");
        }
        let mut negatives = 0usize;
        for (index, exponent) in unit.exponents.iter().enumerate() {
            if *exponent >= 0 {
                continue;
            }
            if negatives > 0 {
                text.push(' ');
            }
            let shown = if has_positive { -*exponent } else { *exponent };
            let name = UnitId::from_index(index).map_or("unit", |id| display_name(id, plural));
            push_term(&mut text, name, shown);
            negatives += 1;
        }
    }
    text
}

/// Render the factors a conversion target wrote, in written order.
///
/// The factors written at zero or a positive exponent come first, then `" / "`
/// and the negated ones, each as `name^n` when the exponent is not exactly one,
/// so `m*m` is `m m`, `h/h` is `h / h` and `cm^0*m` is `cm^0 m`. Repeats and
/// pairs that cancel are kept, because they are what was asked for. An alias
/// keeps the spelling it was written with (`hrs`), while a unit with a
/// written-out form still agrees with the coefficient (`1 inch`, `2 inches`).
/// `plural` makes the same choice as [`format_unit`].
pub fn format_written(written: Written, plural: bool) -> String {
    let has_non_negative = written.factors().any(|factor| factor.exponent >= 0);
    let mut positive = String::new();
    let mut negative = String::new();
    for factor in written.factors() {
        let named = factor.unit.definition().plural.is_some();
        let name = if named {
            display_name(factor.unit, plural)
        } else {
            factor.spelling
        };
        if factor.exponent >= 0 {
            if !positive.is_empty() {
                positive.push(' ');
            }
            push_term(&mut positive, name, factor.exponent);
        } else {
            if !negative.is_empty() {
                negative.push(' ');
            }
            let shown = if has_non_negative {
                -factor.exponent
            } else {
                factor.exponent
            };
            push_term(&mut negative, name, shown);
        }
    }
    if negative.is_empty() {
        positive
    } else if positive.is_empty() {
        negative
    } else {
        format!("{positive} / {negative}")
    }
}

impl fmt::Display for Unit {
    /// The unit as a result displays it, such as `km / h`; the singular form of a
    /// written-out name, so the inch alone reads `inch`.
    ///
    /// A coefficient's agreement is not visible here, which is why
    /// [`format_unit`] takes it: a quantity renders its unit through that
    /// function, and this one is the unit's own text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&format_unit(*self, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ratio(num: i128, den: i128) -> Rational {
        Rational::new(num, den).expect("valid rational")
    }

    #[test]
    fn table_scales_match_the_checked_constructor() {
        // The table is built with `from_reduced_parts`, which neither reduces nor
        // range-checks; this pins every entry against the checked constructor.
        let expected: [(&str, Rational); UNIT_COUNT] = [
            ("m", ratio(1, 1)),
            ("cm", ratio(1, 100)),
            ("km", ratio(1000, 1)),
            ("mm", ratio(1, 1000)),
            ("in", ratio(127, 5000)),
            ("ft", ratio(381, 1250)),
            ("g", ratio(1, 1)),
            ("kg", ratio(1000, 1)),
            ("s", ratio(1, 1)),
            ("min", ratio(60, 1)),
            ("h", ratio(3600, 1)),
        ];
        assert_eq!(UNITS.len(), UNIT_COUNT);
        for (def, (symbol, scale)) in UNITS.iter().zip(expected.iter()) {
            assert_eq!(def.symbol, *symbol);
            assert_eq!(def.scale, *scale);
            assert_eq!(def.spellings.first(), Some(&def.symbol));
        }
    }

    #[test]
    fn historical_length_factors_are_exact() {
        let inch = UnitId::resolve("in")
            .expect("in is admitted")
            .definition()
            .scale;
        assert_eq!(inch, ratio(127, 5000));
        assert_eq!(inch.numerator(), 127);
        assert_eq!(inch.denominator(), 5000);
        let foot = UnitId::resolve("ft")
            .expect("ft is admitted")
            .definition()
            .scale;
        assert_eq!(foot, ratio(381, 1250));
        assert_eq!(foot.numerator(), 381);
        assert_eq!(foot.denominator(), 1250);
        // Twelve inches really are one foot, exactly.
        assert_eq!(foot.checked_div(inch).unwrap(), ratio(12, 1));
    }

    #[test]
    fn resolution_covers_only_the_admitted_spellings() {
        for def in UNITS.iter() {
            for spelling in def.spellings {
                let id = UnitId::resolve(spelling).expect("every spelling resolves");
                assert_eq!(id.symbol(), def.symbol);
            }
        }
        for unknown in [
            "", "M", "KM", "mile", "miles", "yard", "celsius", "usd", "mins ",
        ] {
            assert_eq!(UnitId::resolve(unknown), None, "name {unknown:?}");
        }
    }

    #[test]
    fn scale_and_dimension_follow_the_exponents() {
        let metre = UnitId::resolve("m").unwrap();
        let minute = UnitId::resolve("min").unwrap();
        let gram = UnitId::resolve("g").unwrap();
        assert_eq!(Unit::NONE.scale().unwrap(), Rational::ONE);
        assert_eq!(Unit::NONE.dimension(), Dimension::NONE);
        assert!(Unit::NONE.is_empty());
        assert_eq!(Unit::single(metre).scale().unwrap(), Rational::ONE);
        assert_eq!(Unit::single(metre).dimension(), Dimension::LENGTH);
        assert_eq!(Unit::single(minute).dimension(), Dimension::TIME);
        assert_eq!(Unit::single(gram).dimension(), Dimension::MASS);
        // m / s
        let speed = Unit::single(metre)
            .checked_div(Unit::single(UnitId::resolve("s").unwrap()))
            .unwrap();
        assert_eq!(speed.dimension().exponent(0), Some(1));
        assert_eq!(speed.dimension().exponent(2), Some(-1));
        assert_eq!(speed.scale().unwrap(), Rational::ONE);
        assert_eq!(speed.to_string(), "m / s");
        // cm^2 is 1/10000 m^2.
        let square = Unit::single(UnitId::resolve("cm").unwrap())
            .checked_pow(2)
            .unwrap();
        assert_eq!(square.dimension().exponent(0), Some(2));
        assert_eq!(square.scale().unwrap(), ratio(1, 10_000));
        assert_eq!(square.to_string(), "cm^2");
        // kg m / s^2 keeps table order, not the order the factors were written in.
        let force = Unit::single(UnitId::resolve("kg").unwrap())
            .checked_mul(Unit::single(metre))
            .unwrap()
            .checked_div(
                Unit::single(UnitId::resolve("s").unwrap())
                    .checked_pow(2)
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(force.to_string(), "m kg / s^2");
        assert_eq!(force.scale().unwrap(), ratio(1000, 1));
    }

    #[test]
    fn exponents_are_bounded_on_every_combination() {
        let metre = Unit::single(UnitId::resolve("m").unwrap());
        assert_eq!(
            metre
                .checked_pow(MAX_UNIT_EXPONENT)
                .unwrap()
                .exponent(UnitId::resolve("m").unwrap()),
            MAX_UNIT_EXPONENT
        );
        assert_eq!(
            metre.checked_pow(MAX_UNIT_EXPONENT + 1),
            Err(UnitError::ExponentOutOfRange)
        );
        assert_eq!(
            metre
                .checked_pow(MAX_UNIT_EXPONENT)
                .unwrap()
                .checked_mul(metre),
            Err(UnitError::ExponentOutOfRange)
        );
        // Cancelling back into range is fine.
        let high = metre.checked_pow(MAX_UNIT_EXPONENT).unwrap();
        let low = metre.checked_pow(-MAX_UNIT_EXPONENT).unwrap();
        assert!(high.checked_div(high).unwrap().is_empty());
        assert!(high.checked_mul(low).unwrap().is_empty());
    }

    #[test]
    fn oversized_scale_factors_are_reported() {
        let millimetre = Unit::single(UnitId::resolve("mm").unwrap());
        // 10^-18 m^6 fits the stored denominator exactly.
        assert_eq!(
            millimetre.checked_pow(6).unwrap().scale(),
            Ok(ratio(1, 1_000_000_000_000_000_000))
        );
        // 10^-21 m^7 does not.
        assert_eq!(
            millimetre.checked_pow(7).unwrap().scale(),
            Err(UnitError::OutOfRange)
        );
        let kilometre = Unit::single(UnitId::resolve("km").unwrap());
        assert_eq!(
            kilometre.checked_pow(6).unwrap().scale(),
            Ok(ratio(1_000_000_000_000_000_000, 1))
        );
        assert_eq!(
            kilometre.checked_pow(7).unwrap().scale(),
            Err(UnitError::OutOfRange)
        );
    }

    #[test]
    fn rendering_never_starts_a_unit_with_a_number() {
        let second = UnitId::resolve("s").unwrap();
        assert_eq!(Unit::NONE.to_string(), "");
        assert_eq!(
            Unit::single(second).checked_pow(-1).unwrap().to_string(),
            "s^-1"
        );
        assert_eq!(
            Unit::single(second).checked_pow(-2).unwrap().to_string(),
            "s^-2"
        );
        assert_eq!(
            Unit::single(second).checked_pow(3).unwrap().to_string(),
            "s^3"
        );
        let metre = Unit::single(UnitId::resolve("m").unwrap());
        assert_eq!(
            metre
                .checked_div(Unit::single(second).checked_pow(2).unwrap())
                .unwrap()
                .to_string(),
            "m / s^2"
        );
    }

    #[test]
    fn base_names_use_the_canonical_base_units() {
        let metre = Unit::single(UnitId::resolve("m").unwrap());
        let second = Unit::single(UnitId::resolve("s").unwrap());
        let kilogram = Unit::single(UnitId::resolve("kg").unwrap());
        assert_eq!(Dimension::NONE.base_name(), "unitless");
        assert_eq!(metre.dimension().base_name(), "meter");
        assert_eq!(second.dimension().base_name(), "second");
        // The mass base is the kilogram, whatever scale factor a unit carries.
        assert_eq!(kilogram.dimension().base_name(), "kilogram");
        assert_eq!(
            Unit::single(UnitId::resolve("g").unwrap())
                .dimension()
                .base_name(),
            "kilogram"
        );
        // Scaled display units never reach the diagnostic: only the dimension.
        assert_eq!(
            Unit::single(UnitId::resolve("km").unwrap())
                .checked_div(Unit::single(UnitId::resolve("h").unwrap()))
                .unwrap()
                .dimension()
                .base_name(),
            "meter / second"
        );
        assert_eq!(
            metre
                .checked_div(second.checked_pow(2).unwrap())
                .unwrap()
                .dimension()
                .base_name(),
            "meter / second^2"
        );
        assert_eq!(
            kilogram.checked_mul(metre).unwrap().dimension().base_name(),
            "meter kilogram"
        );
        assert_eq!(
            second.checked_pow(-1).unwrap().dimension().base_name(),
            "second^-1"
        );
        // The table still names every admitted unit, and the base names come from
        // it rather than from the symbols.
        for def in UNITS.iter() {
            assert_ne!(def.name, def.symbol);
            assert!(!def.name.contains(' '));
            assert_eq!(def.spellings.first(), Some(&def.symbol));
        }
    }

    /// The written factor `spelling` of the unit `name` stands for.
    fn written_factor(name: &str, spelling: &str, exponent: i32) -> WrittenFactor {
        let unit = UnitId::resolve(name).expect("admitted unit");
        WrittenFactor {
            unit,
            spelling: unit.spelling(spelling).expect("admitted spelling"),
            exponent,
        }
    }

    #[test]
    fn written_factors_keep_their_order_repeats_and_spellings() {
        let mut written = Written::NONE;
        assert!(written.is_empty());
        assert_eq!(written.len(), 0);
        assert_eq!(format_written(written, false), "");
        // A pair that cancels is kept as two factors, in written order.
        assert!(written.push(written_factor("h", "h", 1)));
        assert!(written.push(written_factor("h", "h", -1)));
        assert_eq!(written.len(), 2);
        assert_eq!(format_written(written, false), "h / h");
        // Repeats are kept rather than merged, and each keeps its own spelling.
        let mut repeated = Written::NONE;
        repeated.push(written_factor("m", "m", 1));
        repeated.push(written_factor("m", "meters", 1));
        assert_eq!(format_written(repeated, false), "m meters");
        assert_eq!(
            repeated.factors().collect::<Vec<WrittenFactor>>(),
            vec![
                written_factor("m", "m", 1),
                written_factor("m", "meters", 1)
            ]
        );
        // A factor written at exponent zero is part of the display.
        let mut zero = Written::NONE;
        zero.push(written_factor("cm", "cm", 0));
        zero.push(written_factor("m", "m", 1));
        assert_eq!(format_written(zero, false), "cm^0 m");
        // With no factor at a non-negative exponent the negatives stay in place.
        let mut negative = Written::NONE;
        negative.push(written_factor("cm", "centimetres", -2));
        assert_eq!(format_written(negative, false), "centimetres^-2");
    }

    #[test]
    fn the_written_storage_is_bounded() {
        let metre = written_factor("m", "m", 1);
        let mut written = Written::NONE;
        for _ in 0..MAX_WRITTEN_FACTORS {
            assert!(written.push(metre));
        }
        assert_eq!(written.len(), MAX_WRITTEN_FACTORS);
        assert!(!written.push(metre));
        assert_eq!(written.len(), MAX_WRITTEN_FACTORS);
    }

    #[test]
    fn the_inch_is_written_out_and_agrees_with_the_coefficient() {
        let inch = UnitId::resolve("in").expect("in is admitted");
        assert_eq!(inch.spelling("inches"), Some("inches"));
        assert_eq!(inch.spelling("inch"), Some("inch"));
        assert_eq!(inch.spelling("inches "), None);
        // The unit's own text is the singular form; a quantity chooses.
        assert_eq!(Unit::single(inch).to_string(), "inch");
        assert_eq!(format_unit(Unit::single(inch), false), "inch");
        assert_eq!(format_unit(Unit::single(inch), true), "inches");
        // Agreement reaches a compound unit too.
        let per_second = Unit::single(inch)
            .checked_div(Unit::single(UnitId::resolve("s").unwrap()))
            .unwrap();
        assert_eq!(format_unit(per_second, false), "inch / s");
        assert_eq!(format_unit(per_second, true), "inches / s");
        // The inch is the only unit with a written-out form.
        for def in UNITS.iter() {
            assert_eq!(def.plural.is_some(), def.symbol == "in", "{}", def.symbol);
        }
        assert_eq!(inch.definition().plural, Some("inches"));
        // A written factor of the inch is written out as well.
        let mut written = Written::NONE;
        written.push(written_factor("in", "in", 1));
        assert_eq!(format_written(written, false), "inch");
        assert_eq!(format_written(written, true), "inches");
    }
}
