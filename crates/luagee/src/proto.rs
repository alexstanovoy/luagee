//! Compiled functions: compact 8-byte register bytecode, 16-byte constants, inline field caches, and line numbers.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::value::{LocalHandle, SLOT_BYTES, SlotVal};

/// A register or a constant operand: below 256 a register, from 256 the constant `index - 256`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rk(pub(crate) u16);

impl Rk {
    pub(crate) const CONSTANT: u16 = 256;
    pub(crate) const MAX_CONSTANT: u32 = (u16::MAX - Rk::CONSTANT) as u32;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
}

/// One compact 8-byte instruction. `a` is the destination register unless said otherwise.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Op {
    Move {
        a: u8,
        b: u8,
    },
    LoadK {
        a: u8,
        k: u32,
    },
    /// `R[a] = value`, then skip the next instruction when `skip`.
    LoadBool {
        a: u8,
        value: bool,
        skip: bool,
    },
    /// `R[a..=a + count] = nil`.
    LoadNil {
        a: u8,
        count: u8,
    },
    /// Wraps `R[a]` into a new cell: the register now holds a captured local.
    NewCell {
        a: u8,
    },
    /// `R[a] = value of the cell in R[cell]`.
    GetCell {
        a: u8,
        cell: u8,
    },
    /// `value of the cell in R[cell] = R[b]`.
    SetCell {
        cell: u8,
        b: u8,
    },
    GetUpvalue {
        a: u8,
        upvalue: u8,
    },
    /// `R[a] = upvalues[upvalue]` from the frame cache for a binding read-only in Lua.
    GetUpvalueVal {
        a: u8,
        upvalue: u8,
    },
    SetUpvalue {
        upvalue: u8,
        b: u8,
    },
    /// `R[a] = env[K[k]]` with polymorphic slot hint `cache`.
    GetGlobal {
        a: u8,
        k: u16,
        cache: u16,
    },
    /// Fallback `GetGlobal` when `k` or `cache` exceeds `u16::MAX`.
    GetGlobalLong {
        a: u8,
        k: u32,
    },
    /// `env[K[k]] = R[b]` with polymorphic slot hint `cache`.
    SetGlobal {
        b: u8,
        k: u16,
        cache: u16,
    },
    /// Fallback `SetGlobal` when `k` or `cache` exceeds `u16::MAX`.
    SetGlobalLong {
        b: u8,
        k: u32,
    },
    GetTable {
        a: u8,
        table: u8,
        key: Rk,
    },
    /// `R[a] = upvalues[upvalue][K[k]]` for a binding read-only in Lua, with polymorphic slot hint `cache`.
    GetUpvalueField {
        a: u8,
        upvalue: u8,
        k: u16,
        cache: u16,
    },
    /// `R[a] = R[table][K[k]]` where `K[k]` is a string constant, with polymorphic slot hint `cache`.
    GetField {
        a: u8,
        table: u8,
        k: u16,
        cache: u16,
    },
    SetTable {
        table: u8,
        key: Rk,
        value: Rk,
    },
    /// `R[table][K[k]] = R[value]` where `K[k]` is a string constant, with polymorphic slot hint `cache`.
    SetField {
        table: u8,
        value: u8,
        k: u16,
        cache: u16,
    },
    NewTable {
        a: u8,
        array: u16,
        hash: u16,
    },
    /// `R[a + 1] = R[object]; R[a] = R[object][key]`.
    SelfMethod {
        a: u8,
        object: u8,
        key: Rk,
    },
    /// `R[a + 1] = R[object]; R[a] = R[object][K[k]]` where `K[k]` is a string constant, with slot hint `cache`.
    SelfField {
        a: u8,
        object: u8,
        k: u16,
        cache: u16,
    },
    Add {
        a: u8,
        b: Rk,
        c: Rk,
    },
    AddRR {
        a: u8,
        b: u8,
        c: u8,
    },
    AddRK {
        a: u8,
        b: u8,
        k: u16,
    },
    Sub {
        a: u8,
        b: Rk,
        c: Rk,
    },
    SubRR {
        a: u8,
        b: u8,
        c: u8,
    },
    SubRK {
        a: u8,
        b: u8,
        k: u16,
    },
    Mul {
        a: u8,
        b: Rk,
        c: Rk,
    },
    MulRR {
        a: u8,
        b: u8,
        c: u8,
    },
    MulRK {
        a: u8,
        b: u8,
        k: u16,
    },
    Div {
        a: u8,
        b: Rk,
        c: Rk,
    },
    DivRR {
        a: u8,
        b: u8,
        c: u8,
    },
    DivRK {
        a: u8,
        b: u8,
        k: u16,
    },
    Mod {
        a: u8,
        b: Rk,
        c: Rk,
    },
    ModRR {
        a: u8,
        b: u8,
        c: u8,
    },
    ModRK {
        a: u8,
        b: u8,
        k: u16,
    },
    Pow {
        a: u8,
        b: Rk,
        c: Rk,
    },
    Neg {
        a: u8,
        b: u8,
    },
    Not {
        a: u8,
        b: u8,
    },
    Len {
        a: u8,
        b: u8,
    },
    /// `R[a] = R[first] .. ... .. R[last]`.
    Concat {
        a: u8,
        first: u8,
        last: u8,
    },
    Jump {
        offset: i32,
    },
    /// The next instruction (a jump) runs exactly when `(b == c) == expect`.
    /// `clear` bit 0 / bit 1 clears temporary register `b` / `c` to `nil` after comparing so dead condition
    /// temporaries (e.g. `while weak[1] ~= nil do`) do not pin weak objects on the stack.
    Eq {
        b: Rk,
        c: Rk,
        expect: bool,
        clear: u8,
    },
    /// The next instruction (a jump) runs exactly when `(b < c) == expect`.
    Lt {
        b: Rk,
        c: Rk,
        expect: bool,
        clear: u8,
    },
    /// The next instruction (a jump) runs exactly when `(b <= c) == expect`.
    Le {
        b: Rk,
        c: Rk,
        expect: bool,
        clear: u8,
    },
    /// The next instruction (a jump) runs exactly when `R[a]`'s truth is `expect`.
    /// When `clear` is true, `R[a]` is a dead condition temporary and is cleared to `nil` immediately.
    Test {
        a: u8,
        expect: bool,
        clear: bool,
    },
    /// Calls `R[func]` with `args - 1` arguments (0: up to the top) for `results - 1` results (0: all, setting the
    /// top).
    Call {
        func: u8,
        args: u8,
        results: u8,
    },
    TailCall {
        func: u8,
        args: u8,
    },
    /// Returns `count - 1` values from `R[first]` (0: up to the top).
    Return {
        first: u8,
        count: u8,
    },
    /// Coerces the controls and exposes the initial index, or jumps past the loop when it is outside the bounds.
    ForPrep {
        a: u8,
        offset: i32,
    },
    ForLoop {
        a: u8,
        offset: i32,
    },
    /// Numeric `for` back-edge specialized for implicit step `+1.0`.
    ForLoop1 {
        a: u8,
        offset: i32,
    },
    /// Generic `for` iterator call: invokes `R[a](R[a + 1], R[a + 2])` into `R[a + 3..a + 3 + results]`,
    /// specializing builtin `next` and `ipairs` without stack copies or native call framing.
    ForEachCall {
        a: u8,
        results: u8,
    },
    /// The generic `for`'s test after its call: if `R[a + 3]` is not nil, `R[a + 2] = R[a + 3]` and jump.
    ForEachLoop {
        a: u8,
        offset: i32,
    },
    /// `R[table][start + i] = R[table + 1 + i]` for `count - 1` values (0: up to the top).
    SetList {
        table: u8,
        count: u8,
        start: u32,
    },
    Closure {
        a: u8,
        proto: u32,
    },
    /// Builds a record table in `R[a]` from `Proto::templates[template]` and `R[a + 1..=a + k]`.
    DupTable {
        a: u8,
        template: u32,
    },
    /// `R[a..] = ...`, `count - 1` of them (0: all, setting the top).
    VarArg {
        a: u8,
        count: u8,
    },
}

const OP_BYTES: usize = 8;
const _: () = assert!(std::mem::size_of::<Op>() == OP_BYTES);

/// Where a new closure finds a shared cell in the creating function. Value captures can cache the cell contents in a frame.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Capture {
    CellReg(u8),
    CellUpval(u8),
    ValueReg(u8),
    ValueUpval(u8),
}

/// A local variable's name and where it lives, for error messages.
#[derive(Debug)]
pub(crate) struct LocalInfo {
    pub(crate) name: Box<[u8]>,
    pub(crate) register: u8,
    /// The instructions it is active for: `start..end`.
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// Compile-time record table template for `Op::DupTable`: distinct interned string keys
/// (also rooted in `Proto::constants`).
#[derive(Debug)]
pub(crate) struct TableTemplate {
    pub(crate) keys: Box<[LocalHandle]>,
}

/// Sentinel empty 4-lane polymorphic inline cache (`[0xFFFF; 4]`).
pub(crate) const PIC_EMPTY: u64 = u64::MAX;

/// Records a `u16`-range table entry slot into a 4-lane polymorphic inline cache (MRU in lane 0).
#[inline]
pub(crate) fn pic_record(cell: &AtomicU64, slot: usize) {
    let Ok(s) = u16::try_from(slot) else {
        return;
    };
    if s == u16::MAX {
        return;
    }
    let cur = cell.load(Ordering::Relaxed);
    let s0 = (cur & 0xffff) as u16;
    if s0 == s {
        return;
    }
    let s1 = ((cur >> 16) & 0xffff) as u16;
    let s2 = ((cur >> 32) & 0xffff) as u16;
    let s3 = ((cur >> 48) & 0xffff) as u16;
    let next = if s1 == s {
        u64::from(s) | (u64::from(s0) << 16) | (u64::from(s2) << 32) | (u64::from(s3) << 48)
    } else if s2 == s {
        u64::from(s) | (u64::from(s0) << 16) | (u64::from(s1) << 32) | (u64::from(s3) << 48)
    } else {
        u64::from(s) | (u64::from(s0) << 16) | (u64::from(s1) << 32) | (u64::from(s2) << 48)
    };
    cell.store(next, Ordering::Relaxed);
}

/// A compiled function.
#[derive(Debug)]
pub(crate) struct Proto {
    pub(crate) code: Vec<Op>,
    pub(crate) lines: Box<[u32]>,
    /// Numbers, strings, booleans and nil.
    pub(crate) constants: Vec<SlotVal>,
    /// Per-site 4-entry polymorphic table-entry slot hints (`4 × u16`, `0xFFFF` = empty) for
    /// `GetGlobal`/`SetGlobal`/`GetField`/`SetField`/`SelfField`/`GetUpvalueField`.
    pub(crate) caches: Box<[AtomicU64]>,
    /// Compile-time record table templates referenced by `Op::DupTable`.
    pub(crate) templates: Box<[TableTemplate]>,
    pub(crate) protos: Vec<Arc<Proto>>,
    pub(crate) captures: Box<[Capture]>,
    pub(crate) locals: Box<[LocalInfo]>,
    pub(crate) upvalue_names: Box<[Box<[u8]>]>,
    pub(crate) params: u8,
    pub(crate) vararg: bool,
    pub(crate) registers: u8,
    /// Stable slot index in `Vm::proto_pool` (`u32::MAX` when unregistered or evicted).
    pub(crate) pool_id: AtomicU32,
    /// The chunk's name, as error positions print it.
    pub(crate) chunk: Arc<str>,
    /// The chunk's name as it was given (`@file`, `=name`, or the source itself): `debug.getinfo`'s `source`. The
    /// collector keeps it with the function.
    pub(crate) source: LocalHandle,
    pub(crate) line: u32,
    pub(crate) end_line: u32,
    /// The collector's mark: the collection that last visited this function's constants.
    pub(crate) visited: AtomicU64,
}

// Fixed across targets; includes the native Rust header and Arc's strong/weak counters.
const PROTO_OVERHEAD: usize = 256;
/// What an upvalue's name takes beyond its bytes: the box's pointer and length in the proto's list.
const NAME_OVERHEAD: usize = 16;
/// What a `LocalInfo` entry takes beyond its name's bytes.
const LOCAL_OVERHEAD: usize = 40;
const _: () =
    assert!(std::mem::size_of::<Proto>() + 2 * std::mem::size_of::<usize>() <= PROTO_OVERHEAD);
const _: () = assert!(std::mem::size_of::<LocalInfo>() <= LOCAL_OVERHEAD);

impl Proto {
    /// The bytes this function's code, debug metadata, caches, and constants are counted as.
    pub(crate) fn bytes(&self) -> usize {
        PROTO_OVERHEAD
            + self.code.len() * OP_BYTES
            + self.lines.len() * 4
            + self.caches.len() * 8
            + self.constants.len() * SLOT_BYTES
            + self
                .templates
                .iter()
                .map(|t| 16 + t.keys.len() * 8)
                .sum::<usize>()
            + self.captures.len() * 2
            + self
                .locals
                .iter()
                .map(|local| local.name.len() + LOCAL_OVERHEAD)
                .sum::<usize>()
            + self
                .upvalue_names
                .iter()
                .map(|name| name.len() + NAME_OVERHEAD)
                .sum::<usize>()
    }
}
