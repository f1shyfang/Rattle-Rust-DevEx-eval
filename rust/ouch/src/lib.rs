//! Stage 1 core of the `ouch` archive CLI.
//!
//! This stage provides the pieces the archive layer is built on:
//!
//! * [`codec`] — bounded raw DEFLATE (RFC 1951) helpers with exact consumed
//!   input accounting and decoded length checks.
//! * [`gzip`] — deterministic single-member gzip framing (RFC 1952) over that
//!   codec: a fixed header, an optional `FNAME`, and a trailer carrying the
//!   CRC32 and ISIZE this crate computes itself.
//! * [`fsops`] — descriptor-relative filesystem primitives on top of `rustix`:
//!   no-follow opens, exclusive creation, restrictive staging modes, atomic
//!   no-replace rename, and cleanup limited to owned scratch objects.
//! * [`tar`] — deterministic ustar headers, canonical member paths and a
//!   bounded manifest reader for ordinary ustar and GNU short-name archives.
//! * [`archive`] — packing, listing and extraction of `.tar`, `.tar.gz`, `.tgz`
//!   and standalone `.gz` operands, anchored on directory descriptors.
//! * [`limits`] — the 32 MiB raw/entry and 64 MiB archive byte budgets, plus
//!   the entry, path depth and component ceilings, all enforced before a buffer
//!   is allocated or grown.
//! * [`cli`] — the command surface, help/version aliases and exit statuses.

#![forbid(unsafe_code)]

pub mod archive;
pub mod cli;
pub mod codec;
pub mod error;
pub mod fsops;
pub mod gzip;
pub mod limits;
pub mod tar;

pub use error::{Error, Result};
