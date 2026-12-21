# sd — Streamlined Find-and-Replace

**Best small starter port.** A narrow byte-processing pipeline with a simple, unambiguous specification.

## Scope

Begin with literal string replacement: read bytes, find matches, replace them, and write bytes. A bounded regular-expression subset can follow once its semantics are specified.

## Verification focus

- Exact matching and replacement semantics
- Correct behavior for empty patterns, overlapping matches, and binary input
- Bounds-safe scanning and output construction
- Defined I/O error handling

## Fit with Rattle

The small scope makes this a practical way to test Rattle's Rust dialect and memory-safety proofs without depending on a large standard-library surface.
