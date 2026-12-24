//! Bytecode for the ordered Thompson VM.
//!
//! A compiled [`Program`] is a flat instruction list plus a class table. The
//! compile step is where the pattern becomes bounded: the instruction cap is
//! checked before every emit, and the finished program is validated so the VM
//! never has to trust a jump target, a capture slot or a class index.

use super::limits::MAX_INSTRS;
use super::parse::{Ast, Node, Repeat};

/// One VM instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inst {
    /// Consume exactly this byte.
    Byte(u8),
    /// Consume one ASCII byte from a class.
    Class(u16),
    /// Consume exactly one valid UTF-8 scalar.
    Dot,
    /// Record the current position in a capture slot.
    Save(u8),
    /// Continue at the first target with higher priority than the second.
    Split(u32, u32),
    /// Continue at the target.
    Jmp(u32),
    /// `^`
    AssertStart,
    /// `$`
    AssertEnd,
    /// Accept.
    Match,
}

/// The first bytes any match must consume.
///
/// `None` means the VM cannot prefilter and injects a start thread at every
/// position, which is what an empty match or a leading anchor requires.
pub struct StartBytes {
    set: [bool; 256],
}

impl StartBytes {
    fn allows(&self, byte: u8) -> bool {
        self.set[byte as usize]
    }
}

/// A validated program, ready for the VM.
pub struct Program {
    pub insts: Vec<Inst>,
    pub classes: Vec<Vec<(u8, u8)>>,
    pub slots: usize,
    pub dotall: bool,
    pub multiline: bool,
    pub start_bytes: Option<StartBytes>,
}

/// Reason reported when a pattern needs more than [`MAX_INSTRS`] instructions.
pub const REASON_INSTRS: &str = "this build of sd runs patterns up to 512 instructions";

/// A failure while lowering the tree to bytecode.
#[derive(Debug)]
pub enum CompileError {
    /// The program would need more than [`MAX_INSTRS`] instructions, so the
    /// caret sits one byte past the last pattern byte.
    Instructions,
    /// A self-check found a program the VM could not trust.
    Internal(String),
}

impl CompileError {
    fn internal(reason: &str) -> CompileError {
        CompileError::Internal(reason.to_string())
    }
}

/// Compiles `ast` into a program.
pub fn compile(ast: &Ast, dotall: bool, multiline: bool) -> Result<Program, CompileError> {
    let mut compiler = Compiler {
        insts: Vec::new(),
        classes: Vec::new(),
    };
    // Group 0's start needs no instruction: the VM stamps it when it injects a
    // start thread, so the first executable instruction belongs to the pattern.
    compiler.node(&ast.node)?;
    compiler.emit(Inst::Save(1))?;
    compiler.emit(Inst::Match)?;

    let mut program = Program {
        insts: compiler.insts,
        classes: compiler.classes,
        slots: 2 * (ast.groups + 1),
        dotall,
        multiline,
        start_bytes: None,
    };
    program.validate()?;
    program.start_bytes = start_info(&program);
    Ok(program)
}

impl Program {
    /// Checks every jump target, capture slot and class index.
    ///
    /// Compilation only ever patches in these values itself, so a failure here
    /// means the compiler and the VM disagree; it is reported rather than
    /// trusted.
    fn validate(&self) -> Result<(), CompileError> {
        if self.insts.len() > MAX_INSTRS {
            return Err(CompileError::Instructions);
        }
        for inst in &self.insts {
            match *inst {
                Inst::Split(first, second) => {
                    if first as usize >= self.insts.len() || second as usize >= self.insts.len() {
                        return Err(CompileError::internal(
                            "this build of sd cannot validate a split target",
                        ));
                    }
                }
                Inst::Jmp(target) => {
                    if target as usize >= self.insts.len() {
                        return Err(CompileError::internal(
                            "this build of sd cannot validate a jump target",
                        ));
                    }
                }
                Inst::Save(slot) => {
                    if slot as usize >= self.slots {
                        return Err(CompileError::internal(
                            "this build of sd cannot validate a capture slot",
                        ));
                    }
                }
                Inst::Class(class) => {
                    if class as usize >= self.classes.len() {
                        return Err(CompileError::internal(
                            "this build of sd cannot validate a class index",
                        ));
                    }
                }
                Inst::Byte(_) | Inst::Dot | Inst::AssertStart | Inst::AssertEnd | Inst::Match => {}
            }
        }
        Ok(())
    }
}

struct Compiler {
    insts: Vec<Inst>,
    classes: Vec<Vec<(u8, u8)>>,
}

impl Compiler {
    fn emit(&mut self, inst: Inst) -> Result<usize, CompileError> {
        if self.insts.len() >= MAX_INSTRS {
            return Err(CompileError::Instructions);
        }
        self.insts.push(inst);
        Ok(self.insts.len() - 1)
    }

    fn patch_split_first(&mut self, at: usize, target: usize) {
        if let Inst::Split(_, second) = self.insts[at] {
            self.insts[at] = Inst::Split(target as u32, second);
        }
    }

    fn patch_split_second(&mut self, at: usize, target: usize) {
        if let Inst::Split(first, _) = self.insts[at] {
            self.insts[at] = Inst::Split(first, target as u32);
        }
    }

    fn patch_jmp(&mut self, at: usize, target: usize) {
        self.insts[at] = Inst::Jmp(target as u32);
    }

    fn node(&mut self, node: &Node) -> Result<(), CompileError> {
        match node {
            Node::Empty => Ok(()),
            Node::Bytes(bytes) => {
                for byte in bytes {
                    self.emit(Inst::Byte(*byte))?;
                }
                Ok(())
            }
            Node::Class(ranges) => {
                let index = self.classes.len();
                if index > u16::MAX as usize {
                    return Err(CompileError::internal(
                    "this build of sd runs at most 65535 character classes",
                ));
                }
                self.classes.push(ranges.clone());
                self.emit(Inst::Class(index as u16)).map(|_| ())
            }
            Node::Dot => self.emit(Inst::Dot).map(|_| ()),
            Node::AssertStart => self.emit(Inst::AssertStart).map(|_| ()),
            Node::AssertEnd => self.emit(Inst::AssertEnd).map(|_| ()),
            Node::Concat(items) => {
                for item in items {
                    self.node(item)?;
                }
                Ok(())
            }
            Node::Alt(branches) => self.alt(branches),
            Node::Repeat(body, kind) => self.repeat(body, *kind),
            Node::Group(body, Some(index)) => {
                self.emit(Inst::Save((2 * index) as u8))?;
                self.node(body)?;
                self.emit(Inst::Save((2 * index + 1) as u8)).map(|_| ())
            }
            Node::Group(body, None) => self.node(body),
        }
    }

    /// Ordered alternation: each branch is entered by its own split, and the
    /// branches share one jump to the end.
    fn alt(&mut self, branches: &[Node]) -> Result<(), CompileError> {
        let mut jumps = Vec::new();
        for (position, branch) in branches.iter().enumerate() {
            let last = position + 1 == branches.len();
            if last {
                self.node(branch)?;
            } else {
                let split = self.emit(Inst::Split(0, 0))?;
                self.patch_split_first(split, self.insts.len());
                self.node(branch)?;
                let jump = self.emit(Inst::Jmp(0))?;
                jumps.push(jump);
                self.patch_split_second(split, self.insts.len());
            }
        }
        let end = self.insts.len();
        for jump in jumps {
            self.patch_jmp(jump, end);
        }
        Ok(())
    }

    /// Greedy repetitions. The exit is always the split's second target, so a
    /// thread keeps consuming while it can and only then tries the suffix.
    fn repeat(&mut self, body: &Node, kind: Repeat) -> Result<(), CompileError> {
        match kind {
            Repeat::Optional => {
                let split = self.emit(Inst::Split(0, 0))?;
                self.patch_split_first(split, self.insts.len());
                self.node(body)?;
                let end = self.insts.len();
                self.patch_split_second(split, end);
                Ok(())
            }
            Repeat::ZeroOrMore => {
                let split = self.emit(Inst::Split(0, 0))?;
                self.patch_split_first(split, self.insts.len());
                self.node(body)?;
                let jump = self.emit(Inst::Jmp(split as u32))?;
                let end = self.insts.len();
                self.patch_split_second(split, end);
                self.patch_jmp(jump, split);
                Ok(())
            }
            Repeat::OneOrMore => {
                let body_start = self.insts.len();
                self.node(body)?;
                let split = self.emit(Inst::Split(body_start as u32, 0))?;
                let end = self.insts.len();
                self.patch_split_second(split, end);
                Ok(())
            }
        }
    }
}

/// Walks the start closure to learn which bytes may begin a match.
///
/// An assertion or a reachable `Match` makes the answer position dependent, so
/// the walk gives up and the VM injects at every position instead.
fn start_info(program: &Program) -> Option<StartBytes> {
    let mut set = [false; 256];
    let mut seen = vec![false; program.insts.len()];
    let mut stack = vec![0usize];
    while let Some(pc) = stack.pop() {
        if seen[pc] {
            continue;
        }
        seen[pc] = true;
        match program.insts[pc] {
            Inst::Save(_) => stack.push(pc + 1),
            Inst::Split(first, second) => {
                stack.push(first as usize);
                stack.push(second as usize);
            }
            Inst::Jmp(target) => stack.push(target as usize),
            Inst::Byte(byte) => set[byte as usize] = true,
            Inst::Class(class) => {
                for (low, high) in &program.classes[class as usize] {
                    for byte in *low..=*high {
                        set[byte as usize] = true;
                    }
                }
            }
            Inst::Dot => {
                for byte in 0x00..0x80u8 {
                    set[byte as usize] = true;
                }
                for byte in 0xC2..=0xF4u8 {
                    set[byte as usize] = true;
                }
            }
            Inst::Match | Inst::AssertStart | Inst::AssertEnd => return None,
        }
    }
    Some(StartBytes { set })
}

/// True when `byte` may start a match.
pub fn start_allows(program: &Program, byte: u8) -> bool {
    match &program.start_bytes {
        Some(start) => start.allows(byte),
        None => true,
    }
}
