//! Codec tests: raw DEFLATE round trips on ordinary binary data, exact consumed
//! input accounting, length checks and both resource budgets.

mod common;

use ouch::codec::{self, LengthCheck};
use ouch::limits::{ByteBudget, Limits};

#[test]
fn raw_deflate_roundtrip_preserves_ordinary_binary_data() {
    let limits = Limits::default();
    for len in [0usize, 1, 2, 5, 255, 256, 4096, 70_000] {
        let original = common::sample_bytes(len);
        let encoded = codec::deflate_raw(&original, limits).expect("deflate");
        let inflated = codec::inflate_raw(&encoded, limits).expect("inflate");

        assert_eq!(
            inflated.bytes(),
            &original[..],
            "round trip at length {len}"
        );
        assert_eq!(
            inflated.consumed(),
            encoded.len(),
            "consumed at length {len}"
        );
        assert_eq!(inflated.trailing(encoded.len()), 0);
        inflated
            .check(encoded.len(), LengthCheck::exact(len as u64))
            .expect("declared lengths match");
    }
}

#[test]
fn empty_payload_is_a_valid_stream() {
    let limits = Limits::default();
    let encoded = codec::deflate_raw(&[], limits).expect("deflate");
    assert!(
        !encoded.is_empty(),
        "an empty payload still needs an end marker"
    );

    let inflated = codec::inflate_raw(&encoded, limits).expect("inflate");
    assert!(inflated.is_empty());
    assert_eq!(inflated.consumed(), encoded.len());
    inflated
        .check(encoded.len(), LengthCheck::exact(0))
        .expect("zero decoded bytes");
}

#[test]
fn consumed_input_is_exact_and_trailing_bytes_are_reported() {
    let limits = Limits::default();
    let original = common::sample_bytes(2048);
    let encoded = codec::deflate_raw(&original, limits).expect("deflate");

    let mut padded = encoded.clone();
    padded.extend_from_slice(b"not deflate");
    let inflated = codec::inflate_raw(&padded, limits).expect("inflate");
    assert_eq!(inflated.bytes(), &original[..]);
    assert_eq!(inflated.consumed(), encoded.len());
    assert_eq!(inflated.trailing(padded.len()), 11);

    let error = codec::inflate_raw_checked(
        &padded,
        limits,
        LengthCheck {
            decoded: None,
            consumed: None,
            exact_input: true,
        },
    )
    .expect_err("trailing data must be refused");
    assert_eq!(error.exit_code(), 1);
    assert!(error.to_string().contains("trailing data"));
}

#[test]
fn truncated_and_malformed_streams_are_data_failures() {
    let limits = Limits::default();
    let encoded = codec::deflate_raw(&common::sample_bytes(4096), limits).expect("deflate");

    let truncated = &encoded[..encoded.len() / 2];
    let error = codec::inflate_raw(truncated, limits).expect_err("truncated stream");
    assert_eq!(error.exit_code(), 1);

    let error = codec::inflate_raw(&[], limits).expect_err("empty input is not a stream");
    assert_eq!(error.exit_code(), 1);

    let error = codec::inflate_raw(&[0xff; 8], limits).expect_err("invalid block header");
    assert_eq!(error.exit_code(), 1);
}

#[test]
fn length_checks_compare_declared_against_decoded_and_consumed() {
    let limits = Limits::default();
    let original = common::sample_bytes(1000);
    let encoded = codec::deflate_raw(&original, limits).expect("deflate");
    let inflated = codec::inflate_raw(&encoded, limits).expect("inflate");

    inflated
        .check(encoded.len(), LengthCheck::exact(1000))
        .expect("exact lengths");

    let error = inflated
        .check(encoded.len(), LengthCheck::decoded(999))
        .expect_err("decoded length mismatch");
    assert!(error.to_string().contains("decoded length mismatch"));

    let error = inflated
        .check(encoded.len(), LengthCheck::consumed(encoded.len() + 1))
        .expect_err("consumed length mismatch");
    assert!(error.to_string().contains("consumed length mismatch"));
}

#[test]
fn deflate_refuses_payloads_above_the_raw_entry_budget() {
    let limits = Limits::new(1024, 64 * 1024);
    let payload = common::sample_bytes(1025);
    let error = codec::deflate_raw(&payload, limits).expect_err("payload far above the budget");
    assert_eq!(error.exit_code(), 1);
    assert!(error.to_string().contains("raw entry budget exceeded"));
}

#[test]
fn inflate_refuses_to_decode_past_the_raw_entry_budget() {
    let encoded = codec::deflate_raw(&vec![0u8; 8192], Limits::default()).expect("deflate");
    let limits = Limits::new(4096, 64 * 1024);

    let error = codec::inflate_raw(&encoded, limits).expect_err("decoded bytes above the budget");
    assert_eq!(error.exit_code(), 1);
    assert!(error.to_string().contains("raw entry budget exceeded"));
}

#[test]
fn a_bounded_decode_charges_the_budget_it_was_given() {
    // The two ceilings are separate numbers, and a decode is checked against
    // whichever one the caller named rather than against both at once.
    let limits = Limits::new(4096, 5500);
    let entry = codec::deflate_raw(&common::sample_bytes(3000), limits).expect("deflate");

    let archive = limits.archive_budget();
    let first = codec::inflate_raw_bounded(&entry, archive).expect("first decode");
    assert_eq!(first.len(), 3000);

    // The same stream against a smaller archive budget is refused, and the
    // refusal happens before the buffer grows past it.
    let error = codec::inflate_raw_bounded(&entry, ByteBudget::new("archive", 2000))
        .expect_err("decoded bytes above the archive budget");
    assert_eq!(error.exit_code(), 1);
    assert!(
        error.to_string().contains("archive budget exceeded"),
        "{error}"
    );

    // A raw entry budget is the other ceiling, and it is not what this decode
    // is charged to.
    let raw = limits.raw_entry_budget();
    assert_eq!(
        codec::inflate_raw_bounded(&entry, raw)
            .expect("raw budget")
            .len(),
        3000
    );
    let error = codec::inflate_raw_bounded(&entry, ByteBudget::new("raw entry", 2999))
        .expect_err("decoded bytes above the raw entry budget");
    assert!(
        error.to_string().contains("raw entry budget exceeded"),
        "{error}"
    );
}
