//! The ordered Thompson VM.
//!
//! Threads live in two preallocated lists and carry their own capture spans, so
//! a match result is exactly the path that produced it. The loop is the classic
//! ordered NFA simulation:
//!
//! * a start thread is appended behind the threads that started earlier, which
//!   makes priority order equal to (start position, alternative order);
//! * a program counter is visited at most once per byte position, so the first
//!   arrival keeps its captures and lower-priority paths are dropped;
//! * reaching `Match` records the accept and prunes every lower-priority thread
//!   at that position, while the higher-priority threads keep running, so a
//!   deeper accept replaces the fallback as soon as it exists.
//!
//! Nothing here recurses, and no allocation happens per input byte: the closure
//! worklist is bounded by the program size, and the fuel counter bounds the work
//! the VM may do at all.

use super::compile::{start_allows, Inst, Program};
use super::limits::{MAX_INSTRS, MAX_SLOTS};

/// A capture slot that never participated in the match.
pub const UNSET: u32 = u32::MAX;

/// Capture spans of one path, in opening order.
#[derive(Clone, Copy)]
pub struct Caps {
    pub slots: [u32; MAX_SLOTS],
}

impl Caps {
    fn new() -> Caps {
        Caps {
            slots: [UNSET; MAX_SLOTS],
        }
    }
}

/// One accepted match with the path that produced it.
#[derive(Clone, Copy)]
pub struct Match {
    pub start: usize,
    pub end: usize,
    pub caps: Caps,
}

#[derive(Clone, Copy)]
struct Thread {
    pc: u32,
    /// Continuation bytes still to pass through a scalar that `Dot` already
    /// validated as a whole. Zero for every other thread.
    skip: u8,
    caps: Caps,
}

/// Reusable search state: two thread lists, one closure worklist and the
/// per-position dedupe stamps.
pub struct Vm {
    clist: Vec<Thread>,
    nlist: Vec<Thread>,
    stack: Vec<(u32, Caps)>,
    stamp: [u32; MAX_INSTRS],
    generation: u32,
    fuel: u64,
    empty: Caps,
}

impl Vm {
    pub fn new() -> Vm {
        Vm {
            clist: Vec::with_capacity(MAX_INSTRS),
            nlist: Vec::with_capacity(MAX_INSTRS),
            stack: Vec::with_capacity(2 * MAX_INSTRS + 2),
            stamp: [0; MAX_INSTRS],
            generation: 0,
            fuel: 0,
            empty: Caps::new(),
        }
    }

    /// Refills the dispatch budget. One budget is shared by every search of one
    /// input unit.
    pub fn reset(&mut self, fuel: u64) {
        self.clist.clear();
        self.nlist.clear();
        self.stack.clear();
        self.fuel = fuel;
    }

    /// Finds the leftmost-first match that starts at or after `from`.
    ///
    /// `Err(())` means the dispatch budget ran out.
    pub fn find(
        &mut self,
        program: &Program,
        input: &[u8],
        from: usize,
    ) -> Result<Option<Match>, ()> {
        let mut clist = std::mem::take(&mut self.clist);
        let mut nlist = std::mem::take(&mut self.nlist);
        let mut stack = std::mem::take(&mut self.stack);
        let mut arena = Arena {
            stack: &mut stack,
            stamp: &mut self.stamp,
            generation: self.generation,
            fuel: self.fuel,
            list_match: false,
            match_pc: program.insts.len() as u32 - 1,
            empty: self.empty,
        };
        let result = run(program, input, from, &mut clist, &mut nlist, &mut arena);
        self.generation = arena.generation;
        self.fuel = arena.fuel;
        self.clist = clist;
        self.nlist = nlist;
        self.stack = stack;
        result
    }
}

/// Bounds the VM may draw on while it runs: the closure worklist, the dedupe
/// stamps and the dispatch budget.
struct Arena<'a> {
    stack: &'a mut Vec<(u32, Caps)>,
    stamp: &'a mut [u32; MAX_INSTRS],
    generation: u32,
    fuel: u64,
    /// True when the list being built already holds an accept, which makes a
    /// freshly injected start pointless.
    list_match: bool,
    match_pc: u32,
    empty: Caps,
}

impl<'a> Arena<'a> {
    fn next_generation(&mut self) {
        if self.generation == u32::MAX {
            for stamp in self.stamp.iter_mut() {
                *stamp = 0;
            }
            self.generation = 1;
        } else {
            self.generation += 1;
        }
    }

    fn charge(&mut self) -> Result<(), ()> {
        if self.fuel == 0 {
            return Err(());
        }
        self.fuel -= 1;
        Ok(())
    }

    /// Adds a thread that is still passing through a multi-byte scalar.
    ///
    /// The same dedupe rule applies: the first arrival at a program counter
    /// keeps the slot for this position.
    fn carry(&mut self, list: &mut Vec<Thread>, thread: Thread) {
        let index = thread.pc as usize;
        if self.stamp[index] == self.generation {
            return;
        }
        self.stamp[index] = self.generation;
        list.push(thread);
    }

    /// Adds the epsilon closure of `pc` to `list`, in priority order.
    ///
    /// The worklist is explicit: a split pushes its lower-priority target first
    /// so the preferred target is expanded first, and a program counter is only
    /// expanded once per generation.
    fn add(
        &mut self,
        program: &Program,
        list: &mut Vec<Thread>,
        pc: u32,
        caps: Caps,
        pos: usize,
        input: &[u8],
    ) -> Result<(), ()> {
        self.stack.clear();
        let mut caps = caps;
        let mut pc = pc;
        loop {
            let index = pc as usize;
            if self.stamp[index] != self.generation {
                self.stamp[index] = self.generation;
                match program.insts[index] {
                    // A consuming instruction ends this chain: the thread waits
                    // for its byte and is charged when the VM runs it.
                    Inst::Byte(_) | Inst::Class(_) | Inst::Dot | Inst::Match => {
                        if index as u32 == self.match_pc {
                            self.list_match = true;
                        }
                        list.push(Thread { pc, skip: 0, caps });
                    }
                    Inst::Save(slot) => {
                        self.charge()?;
                        caps.slots[slot as usize] = pos as u32;
                        pc += 1;
                        continue;
                    }
                    Inst::Split(first, second) => {
                        self.charge()?;
                        // The preferred target keeps walking; the other one
                        // waits with its own copy of the captures.
                        self.stack.push((second, caps));
                        pc = first;
                        continue;
                    }
                    Inst::Jmp(target) => {
                        self.charge()?;
                        pc = target;
                        continue;
                    }
                    Inst::AssertStart => {
                        self.charge()?;
                        if at_start(input, pos, program.multiline) {
                            pc += 1;
                            continue;
                        }
                    }
                    Inst::AssertEnd => {
                        self.charge()?;
                        if at_end(input, pos, program.multiline) {
                            pc += 1;
                            continue;
                        }
                    }
                }
            }
            // This chain is done: resume the last split that is still pending.
            match self.stack.pop() {
                Some((next, next_caps)) => {
                    pc = next;
                    caps = next_caps;
                }
                None => return Ok(()),
            }
        }
    }
}

fn run(
    program: &Program,
    input: &[u8],
    from: usize,
    clist: &mut Vec<Thread>,
    nlist: &mut Vec<Thread>,
    arena: &mut Arena,
) -> Result<Option<Match>, ()> {
    let length = input.len();
    if from > length {
        return Ok(None);
    }
    let empty = arena.empty;
    let mut best: Option<Match> = None;
    let mut pos = from;

    clist.clear();
    arena.next_generation();

    loop {
        if pos > length {
            return Ok(best);
        }
        // A start discovered here is a later match, so it goes behind the
        // threads inherited from the previous position. It is pointless once an
        // accept is in the list or has already been recorded.
        if best.is_none() && !arena.list_match {
            inject(program, clist, pos, &empty, arena, input)?;
        }
        if clist.is_empty() {
            if best.is_some() {
                return Ok(best);
            }
            // Nothing is running: keep looking for a start.
            arena.list_match = false;
            pos += 1;
            arena.next_generation();
            continue;
        }
        arena.next_generation();
        nlist.clear();
        arena.list_match = false;
        let mut index = 0;
        while index < clist.len() {
            let pc = clist[index].pc;
            let skip = clist[index].skip;
            index += 1;
            arena.charge()?;
            if skip > 0 {
                // One byte of a scalar that was already validated as a whole.
                if pos < length {
                    let caps = clist[index - 1].caps;
                    if skip == 1 {
                        arena.add(program, nlist, pc, caps, pos + 1, input)?;
                    } else {
                        arena.carry(
                            nlist,
                            Thread {
                                pc,
                                skip: skip - 1,
                                caps,
                            },
                        );
                    }
                }
                continue;
            }
            match program.insts[pc as usize] {
                Inst::Byte(byte) => {
                    if pos < length && input[pos] == byte {
                        let caps = clist[index - 1].caps;
                        arena.add(program, nlist, pc + 1, caps, pos + 1, input)?;
                    }
                }
                Inst::Class(class) => {
                    if pos < length && class_matches(&program.classes[class as usize], input[pos]) {
                        let caps = clist[index - 1].caps;
                        arena.add(program, nlist, pc + 1, caps, pos + 1, input)?;
                    }
                }
                Inst::Dot => {
                    if let Some(width) = scalar_width(input, pos, program.dotall) {
                        let caps = clist[index - 1].caps;
                        if width == 1 {
                            arena.add(program, nlist, pc + 1, caps, pos + 1, input)?;
                        } else {
                            arena.carry(
                                nlist,
                                Thread {
                                    pc: pc + 1,
                                    skip: (width - 1) as u8,
                                    caps,
                                },
                            );
                        }
                    }
                }
                Inst::Match => {
                    // The first accept in thread order is the best one seen so
                    // far; lower-priority threads at this position cannot beat
                    // it, so they are dropped.
                    let caps = clist[index - 1].caps;
                    best = Some(Match {
                        start: caps.slots[0] as usize,
                        end: pos,
                        caps,
                    });
                    break;
                }
                Inst::Save(_) | Inst::Split(_, _) | Inst::Jmp(_) => {}
                Inst::AssertStart | Inst::AssertEnd => {}
            }
        }
        if nlist.is_empty() {
            if best.is_some() {
                return Ok(best);
            }
            // Every thread died without a match: drop the list and keep looking
            // for a start further along.
            clist.clear();
            arena.list_match = false;
            pos += 1;
            arena.next_generation();
            continue;
        }
        std::mem::swap(clist, nlist);
        pos += 1;
    }
}

fn inject(
    program: &Program,
    list: &mut Vec<Thread>,
    pos: usize,
    caps: &Caps,
    arena: &mut Arena,
    input: &[u8],
) -> Result<(), ()> {
    if program.start_bytes.is_some() {
        match input.get(pos) {
            // Nothing can start here: no listed byte, or end of input while
            // every start path consumes a byte.
            Some(byte) if start_allows(program, *byte) => {}
            _ => return Ok(()),
        }
    }
    let mut start = *caps;
    start.slots[0] = pos as u32;
    arena.add(program, list, 0, start, pos, input)
}

fn class_matches(ranges: &[(u8, u8)], byte: u8) -> bool {
    ranges
        .iter()
        .any(|(low, high)| byte >= *low && byte <= *high)
}

fn at_start(input: &[u8], pos: usize, multiline: bool) -> bool {
    pos == 0 || (multiline && input.get(pos - 1) == Some(&b'\n'))
}

fn at_end(input: &[u8], pos: usize, multiline: bool) -> bool {
    pos == input.len() || (multiline && input.get(pos) == Some(&b'\n'))
}

/// Width of the one valid UTF-8 scalar at `pos`, or `None`.
///
/// A malformed lead byte, a truncated sequence, an overlong form, a surrogate
/// and a scalar above `U+10FFFF` are all refused, so `.` never consumes bytes
/// that are not text.
pub fn scalar_width(input: &[u8], pos: usize, dotall: bool) -> Option<usize> {
    let first = *input.get(pos)?;
    if first < 0x80 {
        if first == b'\n' && !dotall {
            return None;
        }
        return Some(1);
    }
    let width = match first {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return None,
    };
    if pos + width > input.len() {
        return None;
    }
    let rest = &input[pos + 1..pos + width];
    let lead_ok = match first {
        0xE0 => (0xA0..=0xBF).contains(&rest[0]),
        0xED => (0x80..=0x9F).contains(&rest[0]),
        0xF0 => (0x90..=0xBF).contains(&rest[0]),
        0xF4 => (0x80..=0x8F).contains(&rest[0]),
        _ => true,
    };
    if !lead_ok || rest.iter().any(|byte| *byte & 0xC0 != 0x80) {
        return None;
    }
    Some(width)
}
