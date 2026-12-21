# jql / qsv — Structured Data Parsers and Slicing

A candidate for verified streaming parsers and query or slicing operations over structured data, in the style of jql and qsv.

## Scope

Start with CSV or JSON parsing and a small, explicit set of streaming query and slice operations. Define round-tripping, malformed-input handling, and indexing semantics before adding fast paths.

## Verification focus

- Parser correctness and round-trip properties
- Defined handling of malformed or truncated input
- Bounds-safe slice indexing and buffer mutation
- Contracts for unsafe fast paths, including preconditions and postconditions

## Fit with Rattle

Rattle's `requires` and `ensures` contracts can express and prove that indexing and buffer mutations remain in bounds, including in performance-oriented paths.
