# fend — Unit-Aware Calculator

**Best overall fit.** A pure computation project with very little operating-system or filesystem surface area.

## Scope

Specify and implement the lexer, parser, evaluator, and unit-conversion logic for a unit-aware calculator.

## Verification focus

- Dimensional consistency across arithmetic and conversions
- Defined behavior for invalid expressions and incompatible units
- No division by zero
- No integer or floating-point overflow outside the chosen numeric semantics

## Fit with Rattle

Rattle already includes a verified compiler from a small expression language to x86 executables. A verified expression and unit evaluator builds directly on that strength.
