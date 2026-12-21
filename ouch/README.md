# ouch — Archive Compression and Decompression

**Best for systems and performance proofs.** Archive processing combines binary-format parsing with compression and decompression, where malformed inputs and memory-safety defects are common risks.

## Scope

Wrap a verified codec in a formally verified archive parser. Candidate formats include tar, gzip, and zip; the initial implementation should select a bounded format subset and state its compatibility limits clearly.

## Verification focus

- Header and metadata parsing for malformed or truncated inputs
- Bounds-safe reads, writes, and buffer management
- Correct decompression and round-trip behavior
- Resource limits for hostile archive metadata

## Fit with Rattle

Rattle has demonstrated a zlib implementation reported at about 1.5× the speed of libdeflate, including inline AVX-512 assembly, against a 500-line specification. A verified archive layer is a natural extension of that work.
