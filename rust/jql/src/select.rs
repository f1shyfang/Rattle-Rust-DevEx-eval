//! Query evaluation and selection rendering for the bounded jql rewrite.
//!
//! A selection is a tree of borrowed references plus synthetic arrays: the
//! document is never copied, so the only ownership this module creates is the
//! list of member references a multi-index or multi-path result needs. Later
//! steps of a path chain onto a synthetic array exactly as they would onto a
//! document array, because a synthetic array is a parent like any other.
//!
//! Every node the selection creates is charged to an [`IdBudget`], checked
//! before the node exists, against the pinned 1,048,576 aggregate created ids.
//! Diagnostics never print an unbounded parent: a parent is rendered compactly
//! into an [`Elided`] sink that keeps only the head and tail a
//! [`Cut`] allows, so a diagnostic stays small no matter how large the parent
//! is.

use crate::json::{object_get, Object, Value};
use crate::json_string::Text;
use crate::query::{Query, Step};
use crate::render::{CappedBuf, Mode, Options, RenderError, INDENT};

/// Aggregate ceiling on selection ids one query operation may create.
pub const MAX_CREATED_IDS: usize = 1_048_576;

/// How one diagnostic elides a rendered parent.
///
/// A parent shorter than `max` bytes prints whole; a longer one prints its first
/// `prefix` bytes, `" ... "`, and its last `suffix` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    /// Length at which the render is elided instead of printed whole.
    pub max: usize,
    /// Bytes kept from the start of an elided render.
    pub prefix: usize,
    /// Bytes kept from the end of an elided render.
    pub suffix: usize,
}

impl Cut {
    /// Missing-key parents: compact, elided at 19 bytes with 7-byte ends.
    pub const MISSING_KEY: Cut = Cut {
        max: 19,
        prefix: 7,
        suffix: 7,
    };

    /// Every other parent diagnostic keeps more context but is still bounded.
    pub const OTHER: Cut = Cut {
        max: 64,
        prefix: 28,
        suffix: 28,
    };
}

/// A selection node: a borrowed document value or a synthetic array.
///
/// Clone copies references and member lists only; a document subtree is never
/// duplicated.
#[derive(Clone, Debug)]
pub enum Selection<'v, 'a> {
    /// A value borrowed from the parsed document.
    Value(&'v Value<'a>),
    /// An ordered synthetic array of members.
    Array(Vec<Selection<'v, 'a>>),
}

impl Selection<'_, '_> {
    /// The JSON kind name of this selection node.
    pub fn kind(&self) -> &'static str {
        match self {
            Selection::Value(value) => value.kind(),
            Selection::Array(_) => "array",
        }
    }
}

/// The charge account for selection ids, checked before each node is created.
#[derive(Debug, Default)]
pub struct IdBudget {
    created: usize,
}

impl IdBudget {
    /// An empty account with the full production ceiling.
    pub fn new() -> Self {
        Self { created: 0 }
    }

    /// Ids charged so far.
    #[allow(dead_code)]
    pub fn created(&self) -> usize {
        self.created
    }

    /// Charge `count` ids, or refuse before any node is created.
    pub fn spend(&mut self, count: usize) -> Result<(), SelectionError> {
        match self.created.checked_add(count) {
            Some(created) if created <= MAX_CREATED_IDS => {
                self.created = created;
                Ok(())
            }
            _ => Err(SelectionError::IdsExhausted {
                limit: MAX_CREATED_IDS,
            }),
        }
    }
}

/// Why evaluation stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectionError {
    /// A quoted key named no entry in its object parent.
    MissingKey {
        /// The key as a bounded JSON string, quotes included.
        key: String,
        parent: String,
    },
    /// A key step found a parent that is not an object.
    NotObject {
        parent: String,
        kind: &'static str,
    },
    /// A range step found a parent that is not an array.
    NotArray {
        parent: String,
        kind: &'static str,
    },
    /// An index step found no item, whether or not the parent was an array.
    IndexOutOfBounds {
        index: usize,
        parent: String,
    },
    /// A range endpoint fell outside its parent array.
    RangeOutOfBounds {
        start: usize,
        end: usize,
        parent: String,
    },
    /// The operation asked for more selection ids than the budget allows.
    IdsExhausted { limit: usize },
}

impl SelectionError {
    /// Stable, machine-readable identifier for this failure.
    #[allow(dead_code)]
    pub fn code(&self) -> &'static str {
        match self {
            SelectionError::MissingKey { .. } => "select.missing_key",
            SelectionError::NotObject { .. } => "select.not_object",
            SelectionError::NotArray { .. } => "select.not_array",
            SelectionError::IndexOutOfBounds { .. } => "select.index_out_of_bounds",
            SelectionError::RangeOutOfBounds { .. } => "select.range_out_of_bounds",
            SelectionError::IdsExhausted { .. } => "limit.selection_ids",
        }
    }

    /// The runtime wording for this failure.
    pub fn message(&self) -> String {
        match self {
            SelectionError::MissingKey { key, parent } => {
                format!("Key {key} doesn't exist in parent {parent}")
            }
            SelectionError::NotObject { parent, kind } => {
                format!("Value {parent} is not a JSON object ({kind})")
            }
            SelectionError::NotArray { parent, kind } => {
                format!("Value {parent} is not a JSON array ({kind})")
            }
            SelectionError::IndexOutOfBounds { index, parent } => {
                format!("Index {index} in parent {parent} is out of bounds")
            }
            SelectionError::RangeOutOfBounds { start, end, parent } => {
                format!("Range [{start}:{end}] in parent {parent} is out of bounds")
            }
            SelectionError::IdsExhausted { limit } => {
                format!("Query selects more than {limit} values")
            }
        }
    }
}

/// Evaluate a query against one document, charging every created node.
pub fn select<'v, 'a>(
    root: &'v Value<'a>,
    query: &Query<'_>,
    ids: &mut IdBudget,
) -> Result<Selection<'v, 'a>, SelectionError> {
    let mut results: Vec<Selection<'v, 'a>> = Vec::with_capacity(query.paths.len());
    for path in &query.paths {
        // Every path starts from the unchanged root.
        let mut current = Selection::Value(root);
        ids.spend(1)?;
        for step in &path.steps {
            current = apply(step, current, ids)?;
        }
        results.push(current);
    }
    if results.len() == 1 {
        match results.pop() {
            Some(only) => Ok(only),
            None => {
                ids.spend(1)?;
                Ok(Selection::Array(Vec::new()))
            }
        }
    } else {
        ids.spend(1)?;
        Ok(Selection::Array(results))
    }
}

fn apply<'v, 'a>(
    step: &Step<'_>,
    current: Selection<'v, 'a>,
    ids: &mut IdBudget,
) -> Result<Selection<'v, 'a>, SelectionError> {
    match step {
        Step::Key(key) => step_key(key.as_ref(), current, ids),
        Step::Indices(indices) => step_indices(indices, current, ids),
        Step::Range { start, end } => step_range(*start, *end, current, ids),
    }
}

fn step_key<'v, 'a>(
    key: &str,
    current: Selection<'v, 'a>,
    ids: &mut IdBudget,
) -> Result<Selection<'v, 'a>, SelectionError> {
    match &current {
        Selection::Value(Value::Object(entries)) => match object_get(entries, key) {
            Some(found) => {
                ids.spend(1)?;
                Ok(Selection::Value(found))
            }
            None => Err(SelectionError::MissingKey {
                key: quote_key(key),
                parent: elide_selection(&current, Cut::MISSING_KEY),
            }),
        },
        Selection::Value(other) => Err(SelectionError::NotObject {
            parent: elide_selection(&current, Cut::OTHER),
            kind: other.kind(),
        }),
        Selection::Array(_) => Err(SelectionError::NotObject {
            parent: elide_selection(&current, Cut::OTHER),
            kind: current.kind(),
        }),
    }
}

fn step_indices<'v, 'a>(
    indices: &[usize],
    current: Selection<'v, 'a>,
    ids: &mut IdBudget,
) -> Result<Selection<'v, 'a>, SelectionError> {
    match &current {
        Selection::Value(Value::Array(items)) => {
            gather(indices, items.len(), &current, ids, |at| {
                Selection::Value(&items[at])
            })
        }
        Selection::Value(_) => {
            // The original tool reports a wrong-parent index with the
            // out-of-bounds diagnostic, keyed on the first index written.
            let index = indices.first().copied().unwrap_or(0);
            Err(SelectionError::IndexOutOfBounds {
                index,
                parent: elide_selection(&current, Cut::OTHER),
            })
        }
        Selection::Array(members) => gather(indices, members.len(), &current, ids, |at| {
            members[at].clone()
        }),
    }
}

/// Apply an index list: one index yields its item, several yield an array in
/// the written order, repetitions included.
fn gather<'v, 'a, F>(
    indices: &[usize],
    len: usize,
    parent: &Selection<'v, 'a>,
    ids: &mut IdBudget,
    member: F,
) -> Result<Selection<'v, 'a>, SelectionError>
where
    F: Fn(usize) -> Selection<'v, 'a>,
{
    if indices.len() == 1 {
        let index = indices[0];
        if index >= len {
            return Err(out_of_bounds(index, parent));
        }
        ids.spend(1)?;
        return Ok(member(index));
    }
    ids.spend(1)?;
    let mut members = Vec::with_capacity(indices.len());
    for &index in indices {
        if index >= len {
            return Err(out_of_bounds(index, parent));
        }
        ids.spend(1)?;
        members.push(member(index));
    }
    Ok(Selection::Array(members))
}

fn step_range<'v, 'a>(
    start: Option<usize>,
    end: Option<usize>,
    current: Selection<'v, 'a>,
    ids: &mut IdBudget,
) -> Result<Selection<'v, 'a>, SelectionError> {
    match &current {
        Selection::Value(Value::Array(items)) => {
            slice(start, end, items.len(), &current, ids, |at| {
                Selection::Value(&items[at])
            })
        }
        Selection::Value(other) => Err(SelectionError::NotArray {
            parent: elide_selection(&current, Cut::OTHER),
            kind: other.kind(),
        }),
        Selection::Array(members) => slice(start, end, members.len(), &current, ids, |at| {
            members[at].clone()
        }),
    }
}

/// Apply an inclusive range: always an array, defaults filled in, reversed when
/// the written pair descends, and `[]` for an empty parent.
fn slice<'v, 'a, F>(
    start: Option<usize>,
    end: Option<usize>,
    len: usize,
    parent: &Selection<'v, 'a>,
    ids: &mut IdBudget,
    member: F,
) -> Result<Selection<'v, 'a>, SelectionError>
where
    F: Fn(usize) -> Selection<'v, 'a>,
{
    if len == 0 {
        // An empty parent has no endpoint to clamp, so every range is empty.
        ids.spend(1)?;
        return Ok(Selection::Array(Vec::new()));
    }
    let first = start.unwrap_or(0);
    let last = end.unwrap_or(len - 1);
    // Endpoint bounds are checked before any arithmetic on them.
    if first >= len || last >= len {
        return Err(SelectionError::RangeOutOfBounds {
            start: first,
            end: last,
            parent: elide_selection(parent, Cut::OTHER),
        });
    }
    let count = if first <= last {
        last - first + 1
    } else {
        first - last + 1
    };
    ids.spend(count.checked_add(1).unwrap_or(usize::MAX))?;
    let mut members = Vec::with_capacity(count);
    if first <= last {
        for at in first..=last {
            members.push(member(at));
        }
    } else {
        for at in (last..=first).rev() {
            members.push(member(at));
        }
    }
    Ok(Selection::Array(members))
}

fn out_of_bounds(index: usize, parent: &Selection<'_, '_>) -> SelectionError {
    SelectionError::IndexOutOfBounds {
        index,
        parent: elide_selection(parent, Cut::OTHER),
    }
}

// Rendering ---------------------------------------------------------------

/// Render a finished selection into a bounded buffer.
///
/// A single value is rendered as that value; a synthetic array is rendered as
/// an array of its members. With `raw_root_strings` a root string prints its
/// decoded text with its entire terminal run of LFs removed, leaving the transport
/// to add the single framing LF it always adds: interior LFs stay, a text that
/// already ends in LFs is framed by exactly one LF, and a text of nothing but LFs
/// renders empty.
pub fn render_selection(
    selection: &Selection<'_, '_>,
    options: Options,
    raw_root_strings: bool,
    buffer: &mut CappedBuf,
) -> Result<(), RenderError> {
    match selection {
        Selection::Value(Value::String(text)) if raw_root_strings => {
            buffer.push_str(text.as_ref().trim_end_matches('\n'))
        }
        Selection::Value(value) => write_value(value, options, buffer, 0),
        Selection::Array(members) => write_members(members, options, buffer, 0),
    }
}

/// Append target for the structural writer, so one writer serves both bounded
/// output and bounded diagnostics.
trait Sink {
    fn put(&mut self, bytes: &[u8]) -> Result<(), RenderError>;

    fn put_byte(&mut self, byte: u8) -> Result<(), RenderError> {
        self.put(&[byte])
    }
}

impl Sink for CappedBuf {
    fn put(&mut self, bytes: &[u8]) -> Result<(), RenderError> {
        self.push_bytes(bytes)
    }
}

/// A sink that keeps a bounded head and tail of one rendering.
struct Elided {
    head: Vec<u8>,
    tail: Vec<u8>,
    total: usize,
    cut: Cut,
}

impl Elided {
    fn new(cut: Cut) -> Self {
        Self {
            head: Vec::new(),
            tail: Vec::new(),
            total: 0,
            cut,
        }
    }

    /// The elided text: whole when it fits the cut, otherwise head and tail
    /// around the marker, both cut on UTF-8 boundaries.
    fn finish(self) -> String {
        if self.total < self.cut.max {
            return String::from_utf8_lossy(&self.head).into_owned();
        }
        let prefix_end = floor_boundary(&self.head, self.cut.prefix);
        let suffix_start = ceil_boundary(&self.tail, self.tail.len().saturating_sub(self.cut.suffix));
        let prefix = String::from_utf8_lossy(&self.head[..prefix_end]).into_owned();
        let suffix = String::from_utf8_lossy(&self.tail[suffix_start..]).into_owned();
        format!("{prefix} ... {suffix}")
    }
}

impl Sink for Elided {
    fn put(&mut self, bytes: &[u8]) -> Result<(), RenderError> {
        for &byte in bytes {
            if self.head.len() < self.cut.max {
                self.head.push(byte);
            }
            if self.cut.suffix > 0 {
                if self.tail.len() == self.cut.suffix {
                    self.tail.remove(0);
                }
                self.tail.push(byte);
            }
            self.total = self.total.saturating_add(1);
        }
        Ok(())
    }
}

/// The largest index at or below `index` that does not sit inside a scalar.
fn floor_boundary(bytes: &[u8], index: usize) -> usize {
    let mut at = index.min(bytes.len());
    while at > 0 && at < bytes.len() && (bytes[at] & 0xc0) == 0x80 {
        at -= 1;
    }
    at
}

/// The smallest index at or above `index` that does not sit inside a scalar.
fn ceil_boundary(bytes: &[u8], index: usize) -> usize {
    let mut at = index.min(bytes.len());
    while at < bytes.len() && (bytes[at] & 0xc0) == 0x80 {
        at += 1;
    }
    at
}

fn elide_selection(selection: &Selection<'_, '_>, cut: Cut) -> String {
    let mut sink = Elided::new(cut);
    let _ = write_selection(selection, Options::COMPACT, &mut sink, 0);
    sink.finish()
}

fn quote_key(key: &str) -> String {
    let mut sink = Elided::new(Cut::OTHER);
    let _ = write_string(key, &mut sink);
    sink.finish()
}

fn write_selection<S: Sink>(
    selection: &Selection<'_, '_>,
    options: Options,
    sink: &mut S,
    depth: usize,
) -> Result<(), RenderError> {
    match selection {
        Selection::Value(value) => write_value(value, options, sink, depth),
        Selection::Array(members) => write_members(members, options, sink, depth),
    }
}

fn write_members<S: Sink>(
    members: &[Selection<'_, '_>],
    options: Options,
    sink: &mut S,
    depth: usize,
) -> Result<(), RenderError> {
    if members.is_empty() {
        return sink.put(b"[]");
    }
    sink.put_byte(b'[')?;
    for (position, member) in members.iter().enumerate() {
        if position > 0 {
            sink.put_byte(b',')?;
        }
        write_break(sink, depth + 1, options.mode)?;
        write_selection(member, options, sink, depth + 1)?;
    }
    write_break(sink, depth, options.mode)?;
    sink.put_byte(b']')
}

fn write_value<S: Sink>(
    value: &Value<'_>,
    options: Options,
    sink: &mut S,
    depth: usize,
) -> Result<(), RenderError> {
    match value {
        Value::Null => sink.put(b"null"),
        Value::Bool(true) => sink.put(b"true"),
        Value::Bool(false) => sink.put(b"false"),
        Value::Number(number) => sink.put(number.literal().as_bytes()),
        Value::String(text) => write_string(text.as_ref(), sink),
        Value::Array(items) => write_array(items, options, sink, depth),
        Value::Object(entries) => write_object(entries, options, sink, depth),
    }
}

fn write_break<S: Sink>(sink: &mut S, depth: usize, mode: Mode) -> Result<(), RenderError> {
    match mode {
        Mode::Compact => Ok(()),
        Mode::Pretty => {
            sink.put_byte(b'\n')?;
            for _ in 0..depth {
                sink.put(INDENT.as_bytes())?;
            }
            Ok(())
        }
    }
}

fn write_array<S: Sink>(
    items: &[Value<'_>],
    options: Options,
    sink: &mut S,
    depth: usize,
) -> Result<(), RenderError> {
    if items.is_empty() {
        return sink.put(b"[]");
    }
    sink.put_byte(b'[')?;
    for (position, item) in items.iter().enumerate() {
        if position > 0 {
            sink.put_byte(b',')?;
        }
        write_break(sink, depth + 1, options.mode)?;
        write_value(item, options, sink, depth + 1)?;
    }
    write_break(sink, depth, options.mode)?;
    sink.put_byte(b']')
}

fn write_object<S: Sink>(
    entries: &Object<'_>,
    options: Options,
    sink: &mut S,
    depth: usize,
) -> Result<(), RenderError> {
    if entries.is_empty() {
        return sink.put(b"{}");
    }
    sink.put_byte(b'{')?;
    if options.sort_keys {
        // Borrowed indices: sorting never moves or copies an entry.
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by(|left, right| entries[*left].0.as_ref().cmp(entries[*right].0.as_ref()));
        for (position, index) in order.iter().enumerate() {
            if position > 0 {
                sink.put_byte(b',')?;
            }
            write_break(sink, depth + 1, options.mode)?;
            write_entry(&entries[*index], options, sink, depth + 1)?;
        }
    } else {
        for (position, entry) in entries.iter().enumerate() {
            if position > 0 {
                sink.put_byte(b',')?;
            }
            write_break(sink, depth + 1, options.mode)?;
            write_entry(entry, options, sink, depth + 1)?;
        }
    }
    write_break(sink, depth, options.mode)?;
    sink.put_byte(b'}')
}

fn write_entry<S: Sink>(
    entry: &(Text<'_>, Value<'_>),
    options: Options,
    sink: &mut S,
    depth: usize,
) -> Result<(), RenderError> {
    write_string(entry.0.as_ref(), sink)?;
    sink.put_byte(b':')?;
    if options.mode == Mode::Pretty {
        sink.put_byte(b' ')?;
    }
    write_value(&entry.1, options, sink, depth)
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn write_string<S: Sink>(text: &str, sink: &mut S) -> Result<(), RenderError> {
    sink.put_byte(b'"')?;
    for &byte in text.as_bytes() {
        match byte {
            b'"' => sink.put(b"\\\"")?,
            b'\\' => sink.put(b"\\\\")?,
            0x08 => sink.put(b"\\b")?,
            0x09 => sink.put(b"\\t")?,
            0x0a => sink.put(b"\\n")?,
            0x0c => sink.put(b"\\f")?,
            0x0d => sink.put(b"\\r")?,
            0x00..=0x1f => {
                sink.put(b"\\u00")?;
                sink.put_byte(HEX[(byte >> 4) as usize])?;
                sink.put_byte(HEX[(byte & 0x0f) as usize])?;
            }
            // Everything else, including non-ASCII UTF-8, is copied verbatim.
            _ => sink.put_byte(byte)?,
        }
    }
    sink.put_byte(b'"')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse;
    use crate::query;

    fn evaluate<'v, 'a>(
        root: &'v Value<'a>,
        text: &str,
    ) -> Result<Selection<'v, 'a>, SelectionError> {
        let parsed = query::parse(text).expect("query should parse");
        let mut ids = IdBudget::new();
        select(root, &parsed, &mut ids)
    }

    /// Render a selection in structural form, without the raw string form.
    fn rendered(selection: &Selection<'_, '_>, options: Options) -> String {
        let mut buffer = CappedBuf::new();
        render_selection(selection, options, false, &mut buffer).expect("render should fit");
        String::from_utf8(buffer.into_bytes()).expect("render should be UTF-8")
    }

    fn compact<'v, 'a>(document: &'v Value<'a>, text: &str) -> String {
        rendered(
            &evaluate(document, text).expect("selection should succeed"),
            Options::COMPACT,
        )
    }

    fn error_of(document: &Value<'_>, text: &str) -> SelectionError {
        evaluate(document, text).expect_err("selection should fail")
    }

    #[test]
    fn ceilings_are_pinned() {
        assert_eq!(MAX_CREATED_IDS, 1_048_576);
        assert_eq!(
            Cut::MISSING_KEY,
            Cut {
                max: 19,
                prefix: 7,
                suffix: 7
            }
        );
        assert_eq!(
            Cut::OTHER,
            Cut {
                max: 64,
                prefix: 28,
                suffix: 28
            }
        );
    }

    #[test]
    fn one_index_yields_its_item() {
        let document = parse(br#"{"a":[10,20,30]}"#).unwrap();
        assert_eq!(compact(&document, r#""a"[2]"#), "30");
        assert_eq!(compact(&document, r#""a"[0]"#), "10");
        assert_eq!(compact(&document, r#""a""#), "[10,20,30]");
        let document = parse(br#"[10,20,30]"#).unwrap();
        assert_eq!(compact(&document, "[2]"), "30");
    }

    #[test]
    fn several_indices_yield_an_ordered_array() {
        let document = parse(br#"{"a":[10,20,30]}"#).unwrap();
        assert_eq!(compact(&document, r#""a"[2,0]"#), "[30,10]");
        // Repetitions are preserved in the written order.
        assert_eq!(compact(&document, r#""a"[1,1,2,1]"#), "[20,20,30,20]");
        assert_eq!(compact(&document, r#""a"[0,2,1]"#), "[10,30,20]");
    }

    #[test]
    fn ranges_default_reverse_and_empty() {
        let document = parse(br#"{"a":[10,20,30]}"#).unwrap();
        assert_eq!(compact(&document, r#""a"[0:2]"#), "[10,20,30]");
        assert_eq!(compact(&document, r#""a"[2:0]"#), "[30,20,10]");
        assert_eq!(compact(&document, r#""a"[1:]"#), "[20,30]");
        assert_eq!(compact(&document, r#""a"[:1]"#), "[10,20]");
        assert_eq!(compact(&document, r#""a"[:]"#), "[10,20,30]");
        assert_eq!(compact(&document, r#""a"[0:0]"#), "[10]");
        // A range always yields an array, even around one item.
        assert_eq!(compact(&document, r#""a"[1:1]"#), "[20]");

        let empty = parse(br#"{"a":[]}"#).unwrap();
        assert_eq!(compact(&empty, r#""a"[:]"#), "[]");
        assert_eq!(compact(&empty, r#""a"[0:]"#), "[]");
        assert_eq!(compact(&empty, r#""a"[4:2]"#), "[]");
    }

    #[test]
    fn range_endpoints_are_checked_before_arithmetic() {
        let document = parse(br#"{"a":[10,20]}"#).unwrap();
        assert_eq!(
            error_of(&document, r#""a"[4:2]"#),
            SelectionError::RangeOutOfBounds {
                start: 4,
                end: 2,
                parent: "[10,20]".to_string(),
            }
        );
        assert_eq!(
            error_of(&document, r#""a"[4:2]"#).message(),
            "Range [4:2] in parent [10,20] is out of bounds"
        );
        // Default endpoints are spelled out in the diagnostic.
        assert_eq!(
            error_of(&document, r#""a"[4:]"#).message(),
            "Range [4:1] in parent [10,20] is out of bounds"
        );
        assert_eq!(
            error_of(&document, r#""a"[:2]"#).message(),
            "Range [0:2] in parent [10,20] is out of bounds"
        );
    }

    #[test]
    fn index_and_missing_key_diagnostics_keep_their_wording() {
        let document = parse(br#"{"a":[0,1]}"#).unwrap();
        assert_eq!(
            error_of(&document, r#""a"[4]"#).message(),
            "Index 4 in parent [0,1] is out of bounds"
        );
        assert_eq!(
            error_of(&document, r#""a"[0,4]"#).message(),
            "Index 4 in parent [0,1] is out of bounds"
        );
        assert_eq!(
            error_of(&document, r#""b""#).message(),
            "Key \"b\" doesn't exist in parent {\"a\":[0,1]}"
        );
        // A key step on a non-object is a wrong-type diagnostic.
        assert_eq!(
            error_of(&document, r#""a"[0]"b""#).message(),
            "Value 0 is not a JSON object (number)"
        );
        // A wrong-parent index keeps the out-of-bounds diagnostic instead.
        assert_eq!(
            error_of(&document, "[0]").message(),
            "Index 0 in parent {\"a\":[0,1]} is out of bounds"
        );
    }

    #[test]
    fn wrong_parent_index_and_range_stay_distinct() {
        let document = parse(b"3").unwrap();
        // The original tool reports a wrong-parent index as out of bounds...
        let index = error_of(&document, "[0]");
        assert_eq!(index.code(), "select.index_out_of_bounds");
        assert_eq!(index.message(), "Index 0 in parent 3 is out of bounds");
        // ...and a wrong-parent range as a wrong type.
        let range = error_of(&document, "[0:1]");
        assert_eq!(range.code(), "select.not_array");
        assert_eq!(range.message(), "Value 3 is not a JSON array (number)");
        // The object counterpart keeps the wrong-type wording too.
        assert_eq!(
            error_of(&document, r#""x""#).message(),
            "Value 3 is not a JSON object (number)"
        );
    }

    #[test]
    fn chaining_reads_synthetic_arrays() {
        let document = parse(br#"{"a":[[1,2],[3,4],[5,6]]}"#).unwrap();
        // Multi-index creates a synthetic array; later steps chain onto it.
        assert_eq!(compact(&document, r#""a"[2,0][0]"#), "[5,6]");
        assert_eq!(compact(&document, r#""a"[2,0][0,1]"#), "[[5,6],[1,2]]");
        assert_eq!(compact(&document, r#""a"[0:1][1]"#), "[3,4]");
        assert_eq!(compact(&document, r#""a"[0:1][:]"#), "[[1,2],[3,4]]");
        assert_eq!(compact(&document, r#""a"[2,0][0][1]"#), "6");
        // A key step sees the synthetic array as an array parent.
        assert_eq!(
            error_of(&document, r#""a"[0,1]"b""#).message(),
            "Value [[1,2],[3,4]] is not a JSON object (array)"
        );
        // A synthetic parent bounds-checks like a document array.
        assert_eq!(
            error_of(&document, r#""a"[0,1][2]"#).message(),
            "Index 2 in parent [[1,2],[3,4]] is out of bounds"
        );
    }

    #[test]
    fn several_paths_yield_an_ordered_array() {
        let document = parse(br#"{"a":1,"b":[2,3]}"#).unwrap();
        assert_eq!(compact(&document, r#""a","b""#), "[1,[2,3]]");
        assert_eq!(compact(&document, r#""b"[1],"a""#), "[3,1]");
        // Each path starts from the unchanged root.
        assert_eq!(compact(&document, r#""b","b"[0]"#), "[[2,3],2]");
        assert_eq!(compact(&document, r#""b"[1], "b"[0]"#), "[3,2]");
    }

    #[test]
    fn missing_key_parents_are_cut_to_19_bytes() {
        // 13 bytes: printed whole.
        let document = parse(br#"{"a":1,"b":2}"#).unwrap();
        assert_eq!(
            error_of(&document, r#""c""#).message(),
            "Key \"c\" doesn't exist in parent {\"a\":1,\"b\":2}"
        );
        // 19 bytes: first 7 bytes, marker, last 7 bytes.
        let document = parse(br#"{"a":1,"b":2,"c":3}"#).unwrap();
        assert_eq!(
            error_of(&document, r#""d""#).message(),
            "Key \"d\" doesn't exist in parent {\"a\":1, ... ,\"c\":3}"
        );
        // 18 bytes stays whole.
        let document = parse(br#"{"aaaa":1,"bb":2}"#).unwrap();
        assert_eq!(
            error_of(&document, r#""cc""#).message(),
            "Key \"cc\" doesn't exist in parent {\"aaaa\":1,\"bb\":2}"
        );
    }

    #[test]
    fn parent_cuts_are_utf8_safe_and_bounded() {
        // A three-byte scalar straddling the 7-byte boundary: the cut steps
        // back to the scalar's first byte instead of splitting it.
        let source = "{\"\u{20ac}\u{20ac}x\":1,\"z\":2}";
        let document = parse(source.as_bytes()).unwrap();
        assert_eq!(source.len(), 19);
        let message = error_of(&document, r#""missing""#).message();
        assert_eq!(
            message,
            "Key \"missing\" doesn't exist in parent {\"\u{20ac} ... ,\"z\":2}"
        );
        assert!(!message.contains('\u{fffd}'));

        // A large parent is elided to the other cut, so no diagnostic grows
        // with the document.
        let mut big = String::from("{\"a\":[");
        for index in 0..2_000 {
            if index > 0 {
                big.push(',');
            }
            big.push('1');
        }
        big.push_str("],\"b\":2}");
        let document = parse(big.as_bytes()).unwrap();
        // A missing key keeps the 19-byte cut, so even a huge parent costs a
        // short diagnostic: 7-byte head, marker, 7-byte tail.
        let message = error_of(&document, r#""zz""#).message();
        assert!(message.len() < 60, "{} bytes: {message}", message.len());
        assert!(message.contains(" ... "), "{message}");
        assert!(
            message.starts_with("Key \"zz\" doesn't exist in parent {\"a\":[1"),
            "{message}"
        );
        assert!(message.ends_with(",\"b\":2}"), "{message}");

        // Every other parent diagnostic keeps more context but stays bounded.
        let message = error_of(&document, "[0]").message();
        assert!(message.len() < 100, "{} bytes: {message}", message.len());
        assert!(
            message.starts_with("Index 0 in parent {\"a\":[1,1,1"),
            "{message}"
        );
        assert!(message.ends_with(",\"b\":2} is out of bounds"), "{message}");
    }

    #[test]
    fn quoted_keys_are_escaped() {
        let document = parse(br#"{"a":1}"#).unwrap();
        assert_eq!(
            error_of(&document, "\"a\\nb\"").message(),
            "Key \"a\\nb\" doesn't exist in parent {\"a\":1}"
        );
    }

    #[test]
    fn created_ids_are_budgeted_before_growth() {
        let mut ids = IdBudget::new();
        assert_eq!(ids.created(), 0);
        ids.spend(MAX_CREATED_IDS).expect("the whole budget is available");
        assert_eq!(ids.created(), MAX_CREATED_IDS);
        let error = ids.spend(1).unwrap_err();
        assert_eq!(
            error,
            SelectionError::IdsExhausted {
                limit: MAX_CREATED_IDS
            }
        );
        assert_eq!(ids.created(), MAX_CREATED_IDS);
        assert_eq!(
            IdBudget::new().spend(usize::MAX).unwrap_err().code(),
            "limit.selection_ids"
        );
    }

    #[test]
    fn query_cost_is_charged_per_created_node() {
        let document = parse(br#"{"a":[1,2,3]}"#).unwrap();
        let parsed = query::parse(r#""a"[0,1,2]"#).unwrap();
        let mut ids = IdBudget::new();
        select(&document, &parsed, &mut ids).expect("selection should succeed");
        // Root reference, the key step's value, the array node, three members.
        assert_eq!(ids.created(), 6);

        let parsed = query::parse(r#""a","a"[0]"#).unwrap();
        let mut ids = IdBudget::new();
        select(&document, &parsed, &mut ids).expect("selection should succeed");
        // Two paths: two root references, two key results, one index, one group.
        assert_eq!(ids.created(), 6);
    }

    #[test]
    fn rendering_matches_the_renderer() {
        let document = parse(
            br#"{"z":[1,{"b":"x\u00e9","a":[true,null]}],"a":{"y":18446744073709551615,"x":[]}}"#,
        )
        .unwrap();
        for options in [
            Options::COMPACT,
            Options::PRETTY,
            Options::COMPACT.sorted(),
            Options::PRETTY.sorted(),
        ] {
            for text in ["\"z\"", "\"a\"", "\"z\"[0,1]", "\"z\"[1]", "\"z\"[0:1]"] {
                let selection = evaluate(&document, text).expect("selection should succeed");
                let mut mine = CappedBuf::new();
                render_selection(&selection, options, false, &mut mine).expect("render fits");
                let mut theirs = CappedBuf::new();
                match &selection {
                    Selection::Value(value) => {
                        crate::render::render_into(value, options, &mut theirs)
                            .expect("render fits");
                    }
                    Selection::Array(members) => {
                        let items: Vec<Value<'_>> = members
                            .iter()
                            .map(|member| match member {
                                Selection::Value(value) => (*value).clone(),
                                Selection::Array(_) => {
                                    unreachable!("these queries make one flat array")
                                }
                            })
                            .collect();
                        crate::render::render_into(&Value::Array(items), options, &mut theirs)
                            .expect("render fits");
                    }
                }
                assert_eq!(mine.as_bytes(), theirs.as_bytes(), "{text} {options:?}");
            }
        }
    }

    #[test]
    fn synthetic_arrays_indent_under_their_parent() {
        let document = parse(br#"{"a":[{"b":1},{"c":2}]}"#).unwrap();
        let selection = evaluate(&document, r#""a"[1,0]"#).expect("selection should succeed");
        assert_eq!(
            rendered(&selection, Options::PRETTY),
            "[\n  {\n    \"c\": 2\n  },\n  {\n    \"b\": 1\n  }\n]"
        );
        assert_eq!(
            rendered(&selection, Options::COMPACT),
            "[{\"c\":2},{\"b\":1}]"
        );
        assert_eq!(
            rendered(&selection, Options::COMPACT.sorted()),
            "[{\"c\":2},{\"b\":1}]"
        );

        // A synthetic array nested inside another one indents one level per
        // enclosing group.
        let document = parse(br#"{"a":[[1],[2]]}"#).unwrap();
        let selection = evaluate(&document, r#""a"[0,1][0,0]"#).expect("selection should succeed");
        assert_eq!(
            rendered(&selection, Options::PRETTY),
            "[\n  [\n    1\n  ],\n  [\n    1\n  ]\n]"
        );
    }

    #[test]
    fn raw_root_strings_strip_the_whole_terminal_lf_run() {
        let document =
            parse(br#"{"a":"line\n","b":"plain","c":"one\ntwo\n\n\n","d":"\n\n"}"#).unwrap();

        // One trailing LF goes, as it always did.
        let selection = evaluate(&document, r#""a""#).expect("selection should succeed");
        let mut buffer = CappedBuf::new();
        render_selection(&selection, Options::PRETTY, true, &mut buffer).expect("render fits");
        assert_eq!(buffer.as_bytes(), b"line");

        // Interior LFs stay and the whole terminal run goes.
        let selection = evaluate(&document, r#""c""#).expect("selection should succeed");
        let mut buffer = CappedBuf::new();
        render_selection(&selection, Options::PRETTY, true, &mut buffer).expect("render fits");
        assert_eq!(buffer.as_bytes(), b"one\ntwo");

        // A text of nothing but LFs renders empty, so the framing LF the
        // transport adds is all that reaches standard output.
        let selection = evaluate(&document, r#""d""#).expect("selection should succeed");
        let mut buffer = CappedBuf::new();
        render_selection(&selection, Options::PRETTY, true, &mut buffer).expect("render fits");
        assert!(buffer.is_empty());

        // Without the raw form the value keeps its quotes and escapes.
        let selection = evaluate(&document, r#""c""#).expect("selection should succeed");
        let mut buffer = CappedBuf::new();
        render_selection(&selection, Options::PRETTY, false, &mut buffer).expect("render fits");
        assert_eq!(buffer.as_bytes(), b"\"one\\ntwo\\n\\n\\n\"");

        // A synthetic array always renders structurally, raw form or not.
        let selection = evaluate(&document, r#""a","b""#).expect("selection should succeed");
        let mut buffer = CappedBuf::new();
        render_selection(&selection, Options::COMPACT, true, &mut buffer).expect("render fits");
        assert_eq!(buffer.as_bytes(), b"[\"line\\n\",\"plain\"]");
    }

    #[test]
    fn selection_rendering_is_bounded() {
        let document = parse(b"[1,2,3]").unwrap();
        let selection = evaluate(&document, "[0:2]").expect("selection should succeed");
        let mut buffer = CappedBuf::with_limit(4);
        let error = render_selection(&selection, Options::COMPACT, false, &mut buffer).unwrap_err();
        assert_eq!(error.code(), "limit.output");
        assert_eq!(buffer.as_bytes(), b"[1,2");
    }

    #[test]
    fn intermediate_temporaries_stay_charged() {
        let document = parse(br#"{"a":[{"b":1},{"b":2}]}"#).unwrap();
        for text in [r#""a"[0:1][0]"b""#, r#""a"[1,0][0]"b""#] {
            let parsed = query::parse(text).expect("query should parse");
            let mut ids = IdBudget::new();
            select(&document, &parsed, &mut ids).expect("selection should succeed");
            // Root reference, the key result, the replaced temporary array
            // (node plus its two members), the index into it, the key result.
            assert_eq!(ids.created(), 7, "{text}");
        }
    }

    #[test]
    fn a_query_that_would_exceed_the_id_budget_is_refused() {
        // 2 500 items: one range over this parent asks for 2 502 ids, so 420
        // range paths ask for more than the aggregate ceiling.
        let mut source = String::from("[");
        for index in 0..2_500 {
            if index > 0 {
                source.push(',');
            }
            source.push('1');
        }
        source.push(']');
        let document = parse(source.as_bytes()).unwrap();

        let paths = vec!["[0:2499]"; 420].join(",");
        let parsed = query::parse(&paths).expect("420 range paths fit the query cap");
        let mut ids = IdBudget::new();
        let error = select(&document, &parsed, &mut ids).expect_err("the budget should refuse");
        assert_eq!(error.code(), "limit.selection_ids");
        assert_eq!(
            error.message(),
            format!("Query selects more than {MAX_CREATED_IDS} values")
        );
        assert!(ids.created() <= MAX_CREATED_IDS);

        // Far fewer paths still fit, and are charged exactly.
        let paths = vec!["[0:2499]"; 100].join(",");
        let parsed = query::parse(&paths).unwrap();
        let mut ids = IdBudget::new();
        select(&document, &parsed, &mut ids).expect("100 paths fit");
        // Each path costs its root reference plus the range and its members,
        // and the group array that collects the paths costs one more.
        assert_eq!(ids.created(), 100 * 2_502 + 1);
    }

    #[test]
    fn elided_sinks_keep_head_and_tail_only() {
        let cut = Cut {
            max: 8,
            prefix: 3,
            suffix: 3,
        };
        let mut sink = Elided::new(cut);
        sink.put(b"abcdefghij").expect("elided sinks never fail");
        assert_eq!(sink.total, 10);
        assert_eq!(sink.head.len(), 8);
        assert_eq!(sink.tail.len(), 3);
        assert_eq!(sink.finish(), "abc ... hij");
    }
}
