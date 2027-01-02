//! Compiled functions: compact 4-byte register bytecode, 16-byte constants and field sites, and line numbers.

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

const _: () = assert!(
    Rk::MAX_CONSTANT == luagee_syntax::lower::MAX_RK_CONSTANT,
    "Rk::MAX_CONSTANT must match luagee_syntax::lower::MAX_RK_CONSTANT",
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArithOp {
    Add = 0,
    Sub = 1,
    Mul = 2,
    Div = 3,
    Mod = 4,
    Pow = 5,
}

impl ArithOp {
    #[inline(always)]
    pub(crate) fn from_u8(v: u8) -> ArithOp {
        match v {
            0 => ArithOp::Add,
            1 => ArithOp::Sub,
            2 => ArithOp::Mul,
            3 => ArithOp::Div,
            4 => ArithOp::Mod,
            _ => ArithOp::Pow,
        }
    }
}

/// Bit 31 of a `Proto::lines` entry marks an auxiliary (`AUX`) payload word rather than an opcode word.
pub(crate) const AUX_LINE_BIT: u32 = 0x8000_0000;

/// Comparison kind encoded in `OP_CMP_AUX`'s `b` field.
pub(crate) const CMP_EQ: u8 = 0;
pub(crate) const CMP_LT: u8 = 1;
pub(crate) const CMP_LE: u8 = 2;

// --- Compact 4-byte opcodes ---------------------------------------------------------------------------------
// Hot opcodes (`0..OP_HOT_END`) are contiguous so `run_hot_loop` gets a single dense jump table and `Vm::run`
// checks hot-loop eligibility with a single integer compare (`op < OP_HOT_END`).

pub(crate) const OP_MOVE: u8 = 0;
pub(crate) const OP_LOADK: u8 = 1;
pub(crate) const OP_LOADBOOL: u8 = 2;
pub(crate) const OP_LOADNIL: u8 = 3;
pub(crate) const OP_GETCELL: u8 = 4;
pub(crate) const OP_SETCELL: u8 = 5;
pub(crate) const OP_GETUPVAL: u8 = 6;
pub(crate) const OP_GETUPVAL_VAL: u8 = 7;
pub(crate) const OP_SETUPVAL: u8 = 8;
pub(crate) const OP_GETGLOBAL: u8 = 9;
pub(crate) const OP_SETGLOBAL: u8 = 10;
pub(crate) const OP_GETUPVAL_FIELD: u8 = 11;
pub(crate) const OP_GETFIELD: u8 = 12;
pub(crate) const OP_SETFIELD: u8 = 13;
pub(crate) const OP_SELFFIELD: u8 = 14;
pub(crate) const OP_GETTABLE_R: u8 = 15;
pub(crate) const OP_GETTABLE_K: u8 = 16;
pub(crate) const OP_SETTABLE_RR: u8 = 17;
pub(crate) const OP_SETTABLE_RK: u8 = 18;
pub(crate) const OP_SETTABLE_KR: u8 = 19;
pub(crate) const OP_ADD_RR: u8 = 20;
pub(crate) const OP_ADD_RK: u8 = 21;
pub(crate) const OP_ADD_KR: u8 = 22;
pub(crate) const OP_SUB_RR: u8 = 23;
pub(crate) const OP_SUB_RK: u8 = 24;
pub(crate) const OP_SUB_KR: u8 = 25;
pub(crate) const OP_MUL_RR: u8 = 26;
pub(crate) const OP_MUL_RK: u8 = 27;
pub(crate) const OP_MUL_KR: u8 = 28;
pub(crate) const OP_DIV_RR: u8 = 29;
pub(crate) const OP_DIV_RK: u8 = 30;
pub(crate) const OP_DIV_KR: u8 = 31;
pub(crate) const OP_MOD_RR: u8 = 32;
pub(crate) const OP_MOD_RK: u8 = 33;
pub(crate) const OP_NEG: u8 = 34;
pub(crate) const OP_NOT: u8 = 35;
pub(crate) const OP_LEN: u8 = 36;
pub(crate) const OP_JUMP: u8 = 37;
pub(crate) const OP_EQ_RR: u8 = 38;
pub(crate) const OP_EQ_RK: u8 = 39;
pub(crate) const OP_LT_RR: u8 = 40;
pub(crate) const OP_LT_RK: u8 = 41;
pub(crate) const OP_LT_KR: u8 = 42;
pub(crate) const OP_LE_RR: u8 = 43;
pub(crate) const OP_LE_RK: u8 = 44;
pub(crate) const OP_LE_KR: u8 = 45;
pub(crate) const OP_TEST: u8 = 46;
pub(crate) const OP_FORPREP: u8 = 47;
pub(crate) const OP_FORLOOP: u8 = 48;
pub(crate) const OP_FORLOOP1: u8 = 49;
pub(crate) const OP_FOREACH_CALL: u8 = 50;
pub(crate) const OP_FOREACH_LOOP: u8 = 51;
pub(crate) const OP_CALL: u8 = 52;
pub(crate) const OP_TAILCALL: u8 = 53;
pub(crate) const OP_RETURN: u8 = 54;
pub(crate) const OP_FUEL: u8 = 55;

/// Exclusive upper bound of opcodes dispatched inside `run_hot_loop`.
pub(crate) const OP_HOT_END: u8 = 56;

// Cold, allocating, and long-operand fallback opcodes (`>= OP_HOT_END`).
pub(crate) const OP_NEWCELL: u8 = 56;
pub(crate) const OP_NEWTABLE: u8 = 57;
pub(crate) const OP_NEWTABLE_LONG: u8 = 58;
pub(crate) const OP_DUPTABLE: u8 = 59;
pub(crate) const OP_DUPTABLE_LONG: u8 = 60;
pub(crate) const OP_CONCAT: u8 = 61;
pub(crate) const OP_SETLIST: u8 = 62;
pub(crate) const OP_SETLIST_LONG: u8 = 63;
pub(crate) const OP_CLOSURE: u8 = 64;
pub(crate) const OP_CLOSURE_LONG: u8 = 65;
pub(crate) const OP_VARARG: u8 = 66;
pub(crate) const OP_LOADK_LONG: u8 = 67;
pub(crate) const OP_GETGLOBAL_LONG: u8 = 68;
pub(crate) const OP_SETGLOBAL_LONG: u8 = 69;
pub(crate) const OP_GETUPVAL_FIELD_LONG: u8 = 70;
pub(crate) const OP_GETFIELD_LONG: u8 = 71;
pub(crate) const OP_SETFIELD_LONG: u8 = 72;
pub(crate) const OP_SELFFIELD_LONG: u8 = 73;
pub(crate) const OP_GETTABLE_AUX: u8 = 74;
pub(crate) const OP_SETTABLE_AUX: u8 = 75;
pub(crate) const OP_SELFMETHOD_AUX: u8 = 76;
pub(crate) const OP_ARITH_AUX: u8 = 77;
pub(crate) const OP_CMP_AUX: u8 = 78;
pub(crate) const OP_FORLOOP_LONG: u8 = 79;
pub(crate) const OP_FORLOOP1_LONG: u8 = 80;
pub(crate) const OP_FOREACH_LOOP_LONG: u8 = 81;
pub(crate) const OP_FUEL_LONG: u8 = 82;

/// One compact 4-byte instruction word (or 32-bit `AUX` payload word for wide operands).
///
/// Formats:
/// - `ABC`: `[op: u8][a: u8][b: u8][c: u8]`
/// - `AD`:  `[op: u8][a: u8][d: u16]`
/// - `AE`:  `[op: u8][sbx24: i24]` (signed 24-bit jump offset)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Op(pub(crate) u32);

impl Op {
    #[inline(always)]
    pub(crate) const fn abc(op: u8, a: u8, b: u8, c: u8) -> Op {
        Op((op as u32) | ((a as u32) << 8) | ((b as u32) << 16) | ((c as u32) << 24))
    }

    #[inline(always)]
    pub(crate) const fn ab(op: u8, a: u8, b: u8) -> Op {
        Op((op as u32) | ((a as u32) << 8) | ((b as u32) << 16))
    }

    #[inline(always)]
    pub(crate) const fn a_only(op: u8, a: u8) -> Op {
        Op((op as u32) | ((a as u32) << 8))
    }

    #[inline(always)]
    pub(crate) const fn ad(op: u8, a: u8, d: u16) -> Op {
        Op((op as u32) | ((a as u32) << 8) | ((d as u32) << 16))
    }

    #[inline(always)]
    pub(crate) const fn jump(offset: i32) -> Op {
        Op((OP_JUMP as u32) | ((offset as u32) << 8))
    }

    #[inline(always)]
    pub(crate) const fn fuel(cost: u32) -> Op {
        debug_assert!(cost <= 0x00ff_ffff);
        Op((OP_FUEL as u32) | (cost << 8))
    }

    #[inline(always)]
    pub(crate) const fn aux(raw: u32) -> Op {
        Op(raw)
    }

    #[inline(always)]
    pub(crate) const fn op(self) -> u8 {
        (self.0 & 0xff) as u8
    }

    #[inline(always)]
    pub(crate) const fn a(self) -> u8 {
        ((self.0 >> 8) & 0xff) as u8
    }

    #[inline(always)]
    pub(crate) const fn b(self) -> u8 {
        ((self.0 >> 16) & 0xff) as u8
    }

    #[inline(always)]
    pub(crate) const fn c(self) -> u8 {
        (self.0 >> 24) as u8
    }

    #[inline(always)]
    pub(crate) const fn d(self) -> u16 {
        (self.0 >> 16) as u16
    }

    #[inline(always)]
    pub(crate) const fn sbx24(self) -> i32 {
        (self.0 as i32) >> 8
    }

    #[inline(always)]
    pub(crate) const fn u24(self) -> u32 {
        self.0 >> 8
    }

    #[inline(always)]
    pub(crate) const fn raw(self) -> u32 {
        self.0
    }

    /// True if this instruction clears a dead condition temporary register before a GC point.
    #[inline(always)]
    pub(crate) const fn clears_condition_temp(self) -> bool {
        match self.op() {
            OP_TEST => (self.b() & 2) != 0,
            OP_EQ_RR | OP_EQ_RK | OP_LT_RR | OP_LT_RK | OP_LT_KR | OP_LE_RR | OP_LE_RK
            | OP_LE_KR | OP_CMP_AUX => (self.a() & 6) != 0,
            _ => false,
        }
    }
}

/// Encodes `(expect, clear)` into the 3-bit comparison `flags` byte (`bit 0 = expect`, `bits 1..3 = clear`).
#[inline(always)]
pub(crate) const fn cmp_flags(expect: bool, clear: u8) -> u8 {
    (expect as u8) | ((clear & 3) << 1)
}

/// Encodes `(expect, clear)` into `OP_TEST`'s `b` flags byte (`bit 0 = expect`, `bit 1 = clear`).
#[inline(always)]
pub(crate) const fn test_flags(expect: bool, clear: bool) -> u8 {
    (expect as u8) | ((clear as u8) << 1)
}

pub(crate) const OP_BYTES: usize = 4;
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

/// Compile-time record table template for `OP_DUPTABLE`: distinct interned string keys
/// (also rooted in `Proto::constants`).
#[derive(Debug)]
pub(crate) struct TableTemplate {
    pub(crate) keys: Box<[LocalHandle]>,
}

/// Per-site field/global interned string key (also rooted in `Proto::constants`) paired with a 4-entry
/// polymorphic table-entry slot cache (`4 × u16`, `0xFFFF` = empty). Fits in 16 bytes for power-of-2 indexing
/// and single-cache-line lookup without touching `Proto::constants`.
#[derive(Debug)]
pub(crate) struct FieldSite {
    pub(crate) key: LocalHandle,
    pub(crate) pic: AtomicU64,
}

pub(crate) const FIELD_SITE_BYTES: usize = 16;
const _: () = assert!(std::mem::size_of::<FieldSite>() == FIELD_SITE_BYTES);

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
    /// Per-site string key + 4-entry polymorphic slot hints for global/field/method ops.
    pub(crate) sites: Box<[FieldSite]>,
    /// Compile-time record table templates referenced by `OP_DUPTABLE`.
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
    /// Stable slot index in `Vm::fuel_profile` (`u32::MAX` until first registered on a `Vm`).
    #[cfg(feature = "profile")]
    pub(crate) profile_id: AtomicU32,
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
    /// Returns the source line at `pc` with the auxiliary-word marker stripped.
    #[inline]
    pub(crate) fn line_at(&self, pc: usize) -> Option<u32> {
        self.lines.get(pc).map(|&line| line & !AUX_LINE_BIT)
    }

    /// True when `code[pc]` is an `AUX` payload word rather than an opcode word.
    #[inline]
    pub(crate) fn is_aux(&self, pc: usize) -> bool {
        self.lines
            .get(pc)
            .is_some_and(|&line| (line & AUX_LINE_BIT) != 0)
    }

    /// Decodes the comparison instruction immediately preceding `next_pc` (used by `MetaCompare`).
    pub(crate) fn decode_compare(&self, next_pc: usize) -> (Rk, Rk, bool, u8) {
        let prev = next_pc - 1;
        if self.is_aux(prev) {
            let op = self.code[prev - 1];
            let aux = self.code[prev].raw();
            debug_assert_eq!(op.op(), OP_CMP_AUX);
            let flags = op.a();
            return (
                Rk((aux & 0xffff) as u16),
                Rk((aux >> 16) as u16),
                (flags & 1) != 0,
                (flags >> 1) & 3,
            );
        }
        let op = self.code[prev];
        let flags = op.a();
        let expect = (flags & 1) != 0;
        let clear = (flags >> 1) & 3;
        match op.op() {
            OP_EQ_RR | OP_LT_RR | OP_LE_RR => {
                (Rk(u16::from(op.b())), Rk(u16::from(op.c())), expect, clear)
            }
            OP_EQ_RK | OP_LT_RK | OP_LE_RK => (
                Rk(u16::from(op.b())),
                Rk(Rk::CONSTANT + u16::from(op.c())),
                expect,
                clear,
            ),
            OP_LT_KR | OP_LE_KR => (
                Rk(Rk::CONSTANT + u16::from(op.b())),
                Rk(u16::from(op.c())),
                expect,
                clear,
            ),
            _ => unreachable!("MetaCompare always resumes after a comparison opcode"),
        }
    }

    /// The bytes this function's code, debug metadata, field sites, and constants are counted as.
    pub(crate) fn bytes(&self) -> usize {
        PROTO_OVERHEAD
            + self.code.len() * OP_BYTES
            + self.lines.len() * 4
            + self.sites.len() * FIELD_SITE_BYTES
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
