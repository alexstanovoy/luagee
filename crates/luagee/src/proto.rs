//! Compiled functions: compact 8-byte register bytecode, 16-byte constants, inline field caches, and line numbers.

use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::AtomicU64;

use crate::LuaError;
use crate::heap::Heap;
use crate::value::{LOCAL_HANDLE_BYTES, LocalHandle, SLOT_BYTES, SlotVal};
use crate::vm::AotEntry;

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
    Sub {
        a: u8,
        b: Rk,
        c: Rk,
    },
    Mul {
        a: u8,
        b: Rk,
        c: Rk,
    },
    Div {
        a: u8,
        b: Rk,
        c: Rk,
    },
    Mod {
        a: u8,
        b: Rk,
        c: Rk,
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
    /// `R[a..] = ...`, `count - 1` of them (0: all, setting the top).
    VarArg {
        a: u8,
        count: u8,
    },
}

const OP_BYTES: usize = 8;
const _: () = assert!(std::mem::size_of::<Op>() == OP_BYTES);

/// Where a new closure finds an upvalue: a cell in the creating function's register, or the creating function's own
/// upvalue.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Capture {
    Register(u8),
    Upvalue(u8),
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

/// Constants before linking. String bytes and scalar values can be shared by independent VMs.
#[derive(Debug)]
pub(crate) enum Constant {
    Nil,
    Boolean(bool),
    Number(f64),
    String(Box<[u8]>),
}

/// A compiled function, independent of the heap that will execute it.
#[derive(Debug)]
pub(crate) struct ProtoTemplate {
    pub(crate) code: Box<[Op]>,
    pub(crate) lines: Box<[u32]>,
    pub(crate) raw_constants: Box<[Constant]>,
    pub(crate) children: Box<[Arc<ProtoTemplate>]>,
    pub(crate) captures: Box<[Capture]>,
    pub(crate) locals: Box<[LocalInfo]>,
    pub(crate) upvalue_names: Box<[Box<[u8]>]>,
    pub(crate) params: u8,
    pub(crate) vararg: bool,
    pub(crate) registers: u8,
    pub(crate) chunk: Arc<str>,
    pub(crate) start_line: u32,
    pub(crate) end_line: u32,
    pub(crate) cache_count: u32,
    pub(crate) bytes: usize,
    pub(crate) tree_bytes: usize,
    pub(crate) max_literal_bytes: usize,
    pub(crate) aot: Option<AotEntry>,
}

/// A template linked into one VM. Closures share the instance and use its constant handles and cache hints.
#[derive(Debug)]
pub(crate) struct ProtoInstance {
    pub(crate) template: Arc<ProtoTemplate>,
    pub(crate) constants: Box<[SlotVal]>,
    /// Per-site table-entry slot hints.
    pub(crate) caches: Box<[AtomicU32]>,
    pub(crate) protos: Box<[Arc<ProtoInstance>]>,
    /// The original source name for debug.getinfo, retained by the collector.
    pub(crate) source: LocalHandle,
    /// The local GC epoch that last visited this instance.
    pub(crate) visited: AtomicU64,
}

impl std::ops::Deref for ProtoInstance {
    type Target = ProtoTemplate;

    #[inline(always)]
    fn deref(&self) -> &ProtoTemplate {
        &self.template
    }
}

// Target-independent charges cover both headers, including both Arcs, and each retained allocation.
const PROTO_OVERHEAD: usize = 280;
const RAW_CONSTANT_BYTES: usize = 24;
const NAME_OVERHEAD: usize = 16;
const LOCAL_OVERHEAD: usize = 40;
const _: () = assert!(
    std::mem::size_of::<ProtoTemplate>()
        + std::mem::size_of::<ProtoInstance>()
        + 4 * std::mem::size_of::<usize>()
        <= PROTO_OVERHEAD
);
const _: () = assert!(std::mem::size_of::<Constant>() <= RAW_CONSTANT_BYTES);
const _: () = assert!(std::mem::size_of::<LocalInfo>() <= LOCAL_OVERHEAD);

impl ProtoTemplate {
    pub(crate) fn storage_bytes(&self, constants: usize, literal_bytes: usize) -> usize {
        PROTO_OVERHEAD
            + self.code.len() * OP_BYTES
            + self.lines.len() * 4
            + self.cache_count as usize * 4
            + constants * (RAW_CONSTANT_BYTES + SLOT_BYTES)
            + literal_bytes
            + self.children.len() * 2 * LOCAL_HANDLE_BYTES
            + self.captures.len() * 2
            + self.chunk.len()
            + 2 * LOCAL_HANDLE_BYTES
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

impl ProtoInstance {
    /// Links a template after the VM has reserved its full tree footprint.
    pub(crate) fn link(
        template: Arc<ProtoTemplate>,
        heap: &mut Heap,
        source: LocalHandle,
    ) -> Result<Arc<Self>, LuaError> {
        let constants = template
            .raw_constants
            .iter()
            .map(|constant| {
                Ok(match constant {
                    Constant::Nil => SlotVal::Nil,
                    Constant::Boolean(value) => SlotVal::Boolean(*value),
                    Constant::Number(value) => SlotVal::Number(*value),
                    Constant::String(bytes) => SlotVal::String(heap.intern(bytes)?),
                })
            })
            .collect::<Result<Box<[_]>, LuaError>>()?;
        let protos = template
            .children
            .iter()
            .map(|child| Self::link(child.clone(), heap, source))
            .collect::<Result<Box<[_]>, LuaError>>()?;
        let caches = (0..template.cache_count)
            .map(|_| AtomicU32::new(0))
            .collect();
        Ok(Arc::new(Self {
            template,
            constants,
            caches,
            protos,
            source,
            visited: AtomicU64::new(0),
        }))
    }
}
