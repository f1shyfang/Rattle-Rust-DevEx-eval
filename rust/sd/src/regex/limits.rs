//! Inclusive caps that bound every regular-expression stage of this build.
//!
//! Every cap is checked *before* the allocation, append or read it guards, so a
//! refused input never grows a buffer past its share.

/// Longest accepted source pattern, in bytes.
pub const MAX_PATTERN: usize = 4096;

/// Longest accepted replacement template, in bytes, measured before unescaping.
pub const MAX_TEMPLATE: usize = 16384;

/// Deepest accepted group nesting.
pub const MAX_DEPTH: usize = 32;

/// Most capturing groups a pattern may open, excluding group 0.
pub const MAX_CAPTURES: usize = 16;

/// Most bytecode instructions a compiled pattern may hold.
pub const MAX_INSTRS: usize = 512;

/// Largest input unit handed to the matcher.
pub const MAX_UNIT: usize = 8 << 20;

/// Largest aggregate an across-mode read may stage.
pub const MAX_AGGREGATE: usize = 64 << 20;

/// Largest output this build produces for one unit.
pub const MAX_OUTPUT: usize = 64 << 20;

/// Most VM dispatches charged to one unit's searches.
pub const MAX_DISPATCHES: u64 = 64_000_000;

/// Capture slots: group 0 plus every capturing group, two slots each.
pub const MAX_SLOTS: usize = 2 * (MAX_CAPTURES + 1);
