//! Bounded raw DEFLATE helpers.
//!
//! Only RFC 1951 raw streams are produced and accepted: no zlib header, no
//! gzip wrapper, and no streaming convenience types. Both directions work on
//! in-memory buffers whose size is checked against a [`ByteBudget`] before
//! anything is allocated or grown.
//!
//! Decoding reports the exact number of input bytes the stream occupied, so a
//! caller can detect trailing or truncated data, and it can verify the decoded
//! byte count against a declared length.

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

use crate::error::{Error, Result};
use crate::limits::{append_bounded, ByteBudget, Limits, IO_CHUNK};

/// A decoded raw DEFLATE payload plus the exact input span it came from.
#[derive(Debug)]
pub struct Inflated {
    bytes: Vec<u8>,
    consumed: usize,
}

impl Inflated {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Exact number of input bytes the deflate stream occupied.
    pub fn consumed(&self) -> usize {
        self.consumed
    }

    /// Input bytes after the end of the stream that were not consumed.
    pub fn trailing(&self, input_len: usize) -> usize {
        input_len.saturating_sub(self.consumed)
    }

    /// Check the decoded byte count, the consumed byte count and whether the
    /// stream covered the whole input.
    pub fn check(&self, input_len: usize, check: LengthCheck) -> Result<()> {
        if self.consumed > input_len {
            return Err(Error::data(format!(
                "deflate stream consumed {} bytes of a {} byte input",
                self.consumed, input_len
            )));
        }
        if let Some(declared) = check.decoded {
            if declared != self.bytes.len() as u64 {
                return Err(Error::data(format!(
                    "decoded length mismatch: declared {declared} bytes, decoded {} bytes",
                    self.bytes.len()
                )));
            }
        }
        if let Some(declared) = check.consumed {
            if declared != self.consumed {
                return Err(Error::data(format!(
                    "consumed length mismatch: declared {declared} bytes, consumed {} bytes",
                    self.consumed
                )));
            }
        }
        if check.exact_input {
            let trailing = self.trailing(input_len);
            if trailing != 0 {
                return Err(Error::data(format!(
                    "trailing data after deflate stream: {trailing} of {input_len} bytes left unconsumed"
                )));
            }
        }
        Ok(())
    }
}

/// Lengths a decoded stream is checked against.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LengthCheck {
    /// Declared decoded length in bytes.
    pub decoded: Option<u64>,
    /// Declared input span of the stream in bytes.
    pub consumed: Option<usize>,
    /// Reject input bytes left over after the end of the stream.
    pub exact_input: bool,
}

impl LengthCheck {
    /// No expectations.
    pub const NONE: Self = Self {
        decoded: None,
        consumed: None,
        exact_input: false,
    };

    /// Require exactly `decoded` bytes of output.
    pub const fn decoded(decoded: u64) -> Self {
        Self {
            decoded: Some(decoded),
            consumed: None,
            exact_input: false,
        }
    }

    /// Require exactly `decoded` bytes of output from the whole input.
    pub const fn exact(decoded: u64) -> Self {
        Self {
            decoded: Some(decoded),
            consumed: None,
            exact_input: true,
        }
    }

    /// Require a stream span of exactly `consumed` bytes.
    pub const fn consumed(consumed: usize) -> Self {
        Self {
            decoded: None,
            consumed: Some(consumed),
            exact_input: false,
        }
    }
}

/// Compress `input` into a raw DEFLATE stream.
///
/// The raw payload and its encoded form both count against the raw/entry
/// budget, and each is checked before the output buffer grows.
pub fn deflate_raw(input: &[u8], limits: Limits) -> Result<Vec<u8>> {
    deflate_raw_bounded(input, limits.raw_entry_budget(), limits.raw_entry_budget())
}

/// Compress `input` into a raw DEFLATE stream, charging the payload and the
/// encoded form to separate budgets.
///
/// This is how a caller picks which ceiling each direction may reach: a tar is
/// charged to the archive budget while the encoded stream stays inside the raw
/// entry budget, so what is produced can always be read back as one raw
/// payload. Either way the payload is checked before it is compressed and every
/// encoded byte is checked before the output buffer grows.
pub fn deflate_raw_bounded(
    input: &[u8],
    payload_budget: ByteBudget,
    encoded_budget: ByteBudget,
) -> Result<Vec<u8>> {
    payload_budget.check_len(input.len())?;

    let mut encoder = Compress::new(Compression::default(), false);
    let mut output: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; IO_CHUNK.min(encoded_budget.remaining()).max(1)];
    let mut fed = 0usize;

    loop {
        let before_in = encoder.total_in();
        let before_out = encoder.total_out();
        let status = encoder
            .compress(&input[fed..], &mut chunk, FlushCompress::Finish)
            .map_err(|error| Error::data(format!("deflate error: {error}")))?;
        let used = (encoder.total_in() - before_in) as usize;
        let produced = (encoder.total_out() - before_out) as usize;
        fed += used;
        append_bounded(&mut output, &encoded_budget, &chunk[..produced])?;

        match status {
            Status::StreamEnd => break,
            Status::Ok | Status::BufError => {
                if used == 0 && produced == 0 {
                    return Err(Error::data(
                        "deflate stream stalled without reaching its end".to_string(),
                    ));
                }
            }
        }
    }

    if encoder.total_out() as usize != output.len() {
        return Err(Error::data(
            "deflate byte accounting mismatch between the encoder and the buffer".to_string(),
        ));
    }
    Ok(output)
}

/// Decompress a raw DEFLATE stream, bounded by the raw/entry budget.
pub fn inflate_raw(input: &[u8], limits: Limits) -> Result<Inflated> {
    inflate_with_budget(input, limits.raw_entry_budget())
}

/// Decompress a raw DEFLATE stream, charging it to `budget`.
///
/// This is how a caller picks which ceiling a decode may reach: a raw payload
/// is decoded against the raw entry budget, an archive payload carried by one
/// gzip member against the archive budget. Either way the decoded bytes are
/// checked before the buffer grows.
pub fn inflate_raw_bounded(input: &[u8], budget: ByteBudget) -> Result<Inflated> {
    inflate_with_budget(input, budget)
}

/// Decompress a raw DEFLATE stream and check the lengths it must match.
pub fn inflate_raw_checked(input: &[u8], limits: Limits, check: LengthCheck) -> Result<Inflated> {
    let inflated = inflate_raw(input, limits)?;
    inflated.check(input.len(), check)?;
    Ok(inflated)
}

fn inflate_with_budget(input: &[u8], budget: ByteBudget) -> Result<Inflated> {
    let mut decoder = Decompress::new(false);
    let mut bytes: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; IO_CHUNK.min(budget.remaining()).max(1)];
    let mut consumed = 0usize;

    loop {
        let before_in = decoder.total_in();
        let before_out = decoder.total_out();
        let status = decoder
            .decompress(&input[consumed..], &mut chunk, FlushDecompress::None)
            .map_err(|error| Error::data(format!("inflate error: {error}")))?;
        let used = (decoder.total_in() - before_in) as usize;
        let produced = (decoder.total_out() - before_out) as usize;
        consumed += used;
        append_bounded(&mut bytes, &budget, &chunk[..produced])?;

        match status {
            Status::StreamEnd => break,
            Status::Ok | Status::BufError => {
                if used == 0 && produced == 0 {
                    return Err(Error::data(format!(
                        "truncated deflate stream: {} bytes of input did not terminate it",
                        input.len()
                    )));
                }
            }
        }
    }

    if decoder.total_out() as usize != bytes.len() {
        return Err(Error::data(
            "inflate byte accounting mismatch between the decoder and the buffer".to_string(),
        ));
    }
    if consumed != decoder.total_in() as usize {
        return Err(Error::data(
            "inflate input accounting mismatch between the decoder and the reader".to_string(),
        ));
    }

    Ok(Inflated { bytes, consumed })
}
