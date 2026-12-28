//! What a Lua value is: a number, a boolean, nil, or a handle to an object on the interpreter's heap.
//!
//! Public host handles ([`Value`], [`StrId`], [`TableId`], ...) carry an `owner: u64` identity and a full 32-bit
//! generation so cross-interpreter and stale handles are rejected at the API boundary. Inside the VM, registers,
//! constants, cells and table slots use an 8-byte NaN-boxed [`SlotVal`] whose object tags carry a 16-bit truncated
//! arena generation alongside the 32-bit arena index.

use std::fmt;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::Error;

#[cfg(not(any(
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "arm64ec",
    target_arch = "loongarch64",
    all(target_arch = "powerpc", not(target_feature = "spe")),
    target_arch = "powerpc64",
    target_arch = "riscv32",
    target_arch = "riscv64",
    target_arch = "s390x",
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "wasm32",
    target_arch = "wasm64",
)))]
compile_error!(
    "SlotVal NaN-boxing requires a target whose floating-point operations cannot emit arbitrary or all-ones NaN payloads colliding with TAGGED (0xfff9..=0xffff)"
);

/// Shift for the 16-bit NaN-box kind tag in bits 48..63.
const TAG_SHIFT: u32 = 48;
/// Lowest tagged (non-number) bit pattern.
/// Every finite double, infinity, and canonical quiet NaN (`0x7ff8_0000_0000_0000` or `0xfff8_0000_0000_0000`)
/// sits strictly below `TAGGED`.
const TAGGED: u64 = 0xfff9 << TAG_SHIFT;

pub(crate) const TAG_STRING: u16 = 0xfffa;
pub(crate) const TAG_TABLE: u16 = 0xfffb;
pub(crate) const TAG_FUNCTION: u16 = 0xfffc;
pub(crate) const TAG_USERDATA: u16 = 0xfffd;
pub(crate) const TAG_THREAD: u16 = 0xfffe;
pub(crate) const TAG_CELL: u16 = 0xffff;

const NZ_TAG_CELL: NonZeroU64 = NonZeroU64::new((TAG_CELL as u64) << TAG_SHIFT).unwrap();

const NIL_BITS: u64 = TAGGED;
const FALSE_BITS: u64 = TAGGED | 1;
const TRUE_BITS: u64 = TAGGED | 2;
const FIRST_OBJECT_BITS: u64 = (TAG_STRING as u64) << TAG_SHIFT;
const PAYLOAD_MASK: u64 = (1u64 << TAG_SHIFT) - 1;
const CANON_NAN_BITS: u64 = crate::number::det::CANON_NAN.to_bits();

/// Internal 8-byte typed object handle:
/// - bits 48..63: NaN-box kind tag (`0xfffa..=0xffff`), always nonzero so `Option<LocalHandle>` is 8 bytes
/// - bits 32..47: truncated 16-bit arena generation (`slot.generation as u16`)
/// - bits  0..31: 32-bit arena slot index
///
/// Storing the exact NaN-box kind tag in bits 48..63 makes `LocalHandle` ↔ `SlotVal` conversion a zero-cost
/// bit copy and turns `SlotVal` handle equality into a single 64-bit integer compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct LocalHandle(pub(crate) NonZeroU64);

impl LocalHandle {
    #[inline(always)]
    pub(crate) const fn new(tag: u16, generation: u32, index: u32) -> Self {
        debug_assert!(tag >= TAG_STRING);
        let packed =
            ((tag as u64) << TAG_SHIFT) | (((generation as u16) as u64) << 32) | (index as u64);
        match NonZeroU64::new(packed) {
            Some(nz) => Self(nz),
            None => unreachable!(),
        }
    }

    #[inline(always)]
    fn from_tagged_bits(tag_nz: NonZeroU64, bits: u64) -> Self {
        debug_assert!((bits >> TAG_SHIFT) == (tag_nz.get() >> TAG_SHIFT));
        Self(tag_nz | bits)
    }

    #[inline(always)]
    pub(crate) const fn index(self) -> u32 {
        self.0.get() as u32
    }

    #[inline(always)]
    pub(crate) const fn gen16(self) -> u16 {
        (self.0.get() >> 32) as u16
    }

    #[inline(always)]
    pub(crate) const fn tag(self) -> u16 {
        (self.0.get() >> TAG_SHIFT) as u16
    }

    #[inline(always)]
    pub(crate) const fn with_full_gen(self, full_generation: u32, owner: u64) -> Handle {
        debug_assert!((full_generation as u16) == self.gen16());
        Handle {
            local: ((full_generation as u64) << 32) | (self.index() as u64),
            owner,
        }
    }
}

/// Interpreter ownership is host-only metadata; scripts hash and display only local slot identities.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Handle {
    pub(crate) local: u64,
    pub(crate) owner: u64,
}

impl Handle {
    #[inline(always)]
    pub(crate) const fn index(self) -> u32 {
        self.local as u32
    }

    #[inline(always)]
    pub(crate) const fn generation(self) -> u32 {
        (self.local >> 32) as u32
    }

    #[inline(always)]
    pub(crate) const fn to_local(self, tag: u16) -> LocalHandle {
        LocalHandle::new(tag, self.generation(), self.index())
    }
}

pub(crate) const LOCAL_HANDLE_BYTES: usize = 8;
pub(crate) const SLOT_BYTES: usize = 8;
static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_owner() -> Result<u64, Error> {
    owner_from(&NEXT_OWNER)
}

#[allow(deprecated, reason = "MSRV 1.85 predates try_update (1.95)")]
fn owner_from(counter: &AtomicU64) -> Result<u64, Error> {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |owner| {
            owner.checked_add(1)
        })
        .map_err(|_| Error::Runtime {
            message: "interpreter identity space exhausted".to_owned(),
            traceback: Vec::new(),
        })
}

/// Decoded view of a [`SlotVal`] for multi-way dispatch.
#[derive(Clone, Copy, Debug)]
pub(crate) enum SlotKind {
    Nil,
    Boolean(bool),
    Number(f64),
    String(LocalHandle),
    Table(LocalHandle),
    Function(LocalHandle),
    Userdata(LocalHandle),
    Thread(LocalHandle),
    Cell(LocalHandle),
}

/// Compact 8-byte NaN-boxed internal VM value used in registers, stacks, constants, cells, and table slots.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub(crate) struct SlotVal(u64);

impl Default for SlotVal {
    #[inline(always)]
    fn default() -> Self {
        SlotVal::NIL
    }
}

impl PartialEq for SlotVal {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        if self.is_number() && other.is_number() {
            self.as_f64_unchecked() == other.as_f64_unchecked()
        } else {
            self.0 == other.0
        }
    }
}

impl fmt::Debug for SlotVal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.decode().fmt(f)
    }
}

impl SlotVal {
    pub(crate) const NIL: SlotVal = SlotVal(NIL_BITS);
    pub(crate) const FALSE: SlotVal = SlotVal(FALSE_BITS);
    pub(crate) const TRUE: SlotVal = SlotVal(TRUE_BITS);
    pub(crate) const ZERO: SlotVal = SlotVal(0);

    #[inline(always)]
    pub(crate) const fn boolean(b: bool) -> SlotVal {
        SlotVal(TAGGED | (1 + b as u64))
    }

    /// Wraps a double produced by internal arithmetic, where every NaN is canonical (`< TAGGED`).
    #[inline(always)]
    pub(crate) const fn number(n: f64) -> SlotVal {
        let bits = n.to_bits();
        debug_assert!(
            bits < TAGGED,
            "non-canonical NaN bits collide with SlotVal tags"
        );
        SlotVal(bits)
    }

    /// Wraps an arbitrary `f64`, canonicalizing any NaN bit pattern (quiet or signaling, any sign or
    /// payload) to `CANON_NAN` (`0x7ff8_0000_0000_0000`), strictly below all tagged values.
    #[inline(always)]
    pub(crate) const fn canonical_number(n: f64) -> SlotVal {
        let bits = n.to_bits();
        if (bits & 0x7fff_ffff_ffff_ffff) > 0x7ff0_0000_0000_0000 {
            SlotVal(CANON_NAN_BITS)
        } else {
            SlotVal(bits)
        }
    }

    #[inline(always)]
    pub(crate) const fn string(id: LocalHandle) -> SlotVal {
        debug_assert!(id.tag() == TAG_STRING);
        SlotVal(id.0.get())
    }

    #[inline(always)]
    pub(crate) const fn table(id: LocalHandle) -> SlotVal {
        debug_assert!(id.tag() == TAG_TABLE);
        SlotVal(id.0.get())
    }

    #[inline(always)]
    pub(crate) const fn function(id: LocalHandle) -> SlotVal {
        debug_assert!(id.tag() == TAG_FUNCTION);
        SlotVal(id.0.get())
    }

    #[inline(always)]
    pub(crate) const fn userdata(id: LocalHandle) -> SlotVal {
        debug_assert!(id.tag() == TAG_USERDATA);
        SlotVal(id.0.get())
    }

    #[inline(always)]
    pub(crate) const fn thread(id: LocalHandle) -> SlotVal {
        debug_assert!(id.tag() == TAG_THREAD);
        SlotVal(id.0.get())
    }

    #[inline(always)]
    pub(crate) const fn cell(id: LocalHandle) -> SlotVal {
        debug_assert!(id.tag() == TAG_CELL);
        SlotVal(id.0.get())
    }

    #[inline(always)]
    pub(crate) const fn is_nil(self) -> bool {
        self.0 == NIL_BITS
    }

    #[inline(always)]
    pub(crate) const fn is_truthy(self) -> bool {
        self.0.wrapping_sub(TAGGED) > 1
    }

    #[inline(always)]
    pub(crate) const fn is_gc_object(self) -> bool {
        self.0 >= FIRST_OBJECT_BITS
    }

    #[inline(always)]
    pub(crate) const fn is_number(self) -> bool {
        self.0 < TAGGED
    }

    #[inline(always)]
    pub(crate) const fn is_nan(self) -> bool {
        self.0 < TAGGED && (self.0 & 0x7fff_ffff_ffff_ffff) > 0x7ff0_0000_0000_0000
    }

    #[inline(always)]
    pub(crate) const fn is_string(self) -> bool {
        (self.0 >> TAG_SHIFT) as u16 == TAG_STRING
    }

    #[inline(always)]
    pub(crate) const fn is_table(self) -> bool {
        (self.0 >> TAG_SHIFT) as u16 == TAG_TABLE
    }

    #[inline(always)]
    pub(crate) const fn is_function(self) -> bool {
        (self.0 >> TAG_SHIFT) as u16 == TAG_FUNCTION
    }

    #[inline(always)]
    pub(crate) const fn same_type(self, other: Self) -> bool {
        if self.0 < TAGGED {
            other.0 < TAGGED
        } else if self.0 >= FIRST_OBJECT_BITS {
            (self.0 >> TAG_SHIFT) == (other.0 >> TAG_SHIFT)
        } else if self.0 == NIL_BITS {
            other.0 == NIL_BITS
        } else {
            other.0 == FALSE_BITS || other.0 == TRUE_BITS
        }
    }

    #[inline(always)]
    pub(crate) const fn is_neg_zero(self) -> bool {
        self.0 == 0x8000_0000_0000_0000
    }

    #[inline(always)]
    pub(crate) const fn raw_bits(self) -> u64 {
        self.0
    }

    #[inline(always)]
    pub(crate) const fn tag_u16(self) -> u16 {
        (self.0 >> TAG_SHIFT) as u16
    }

    #[inline(always)]
    pub(crate) const fn eq_handle(self, id: LocalHandle) -> bool {
        self.0 == id.0.get()
    }

    #[inline(always)]
    pub(crate) const fn as_f64_unchecked(self) -> f64 {
        debug_assert!(self.is_number());
        f64::from_bits(self.0)
    }

    #[inline(always)]
    pub(crate) const fn as_number(self) -> Option<f64> {
        if self.0 < TAGGED {
            Some(f64::from_bits(self.0))
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) const fn as_string(self) -> Option<LocalHandle> {
        if (self.0 >> TAG_SHIFT) as u16 == TAG_STRING {
            match NonZeroU64::new(self.0) {
                Some(nz) => Some(LocalHandle(nz)),
                None => None,
            }
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) const fn as_table(self) -> Option<LocalHandle> {
        if (self.0 >> TAG_SHIFT) as u16 == TAG_TABLE {
            match NonZeroU64::new(self.0) {
                Some(nz) => Some(LocalHandle(nz)),
                None => None,
            }
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) const fn as_function(self) -> Option<LocalHandle> {
        if (self.0 >> TAG_SHIFT) as u16 == TAG_FUNCTION {
            match NonZeroU64::new(self.0) {
                Some(nz) => Some(LocalHandle(nz)),
                None => None,
            }
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) const fn as_userdata(self) -> Option<LocalHandle> {
        if (self.0 >> TAG_SHIFT) as u16 == TAG_USERDATA {
            match NonZeroU64::new(self.0) {
                Some(nz) => Some(LocalHandle(nz)),
                None => None,
            }
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) const fn as_thread(self) -> Option<LocalHandle> {
        if (self.0 >> TAG_SHIFT) as u16 == TAG_THREAD {
            match NonZeroU64::new(self.0) {
                Some(nz) => Some(LocalHandle(nz)),
                None => None,
            }
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) const fn as_cell(self) -> Option<LocalHandle> {
        if (self.0 >> TAG_SHIFT) as u16 == TAG_CELL {
            match NonZeroU64::new(self.0) {
                Some(nz) => Some(LocalHandle(nz)),
                None => None,
            }
        } else {
            None
        }
    }

    /// Extracts a cell handle from a compiler-guaranteed cell register/upvalue slot in the hot loop
    /// without adding an extra tag branch (adding a release tag branch inside `run_hot_loop` spills
    /// `code.ptr` from a register to the stack across the entire dispatch loop).
    ///
    /// Invariant: the bytecode compiler emits `OP_GETCELL`/`OP_SETCELL`/`OP_GETUPVAL`/`OP_SETUPVAL`
    /// and `Capture::Value*` only for slots initialized by `OP_NEWCELL` or inherited cell upvalues;
    /// `test-release` and debug builds enforce the exact `TAG_CELL` match via `debug_assert_eq!`,
    /// and release `Arena` lookups still enforce full bounds and 16-bit generation validation in safe Rust.
    #[inline(always)]
    pub(crate) fn as_cell_unchecked(self) -> LocalHandle {
        debug_assert_eq!(self.tag_u16(), TAG_CELL);
        LocalHandle::from_tagged_bits(NZ_TAG_CELL, self.0)
    }

    #[inline(always)]
    pub(crate) const fn decode(self) -> SlotKind {
        if self.0 < TAGGED {
            return SlotKind::Number(f64::from_bits(self.0));
        }
        let Some(nz) = NonZeroU64::new(self.0) else {
            unreachable!()
        };
        match (self.0 >> TAG_SHIFT) as u16 {
            TAG_STRING => SlotKind::String(LocalHandle(nz)),
            TAG_TABLE => SlotKind::Table(LocalHandle(nz)),
            TAG_FUNCTION => SlotKind::Function(LocalHandle(nz)),
            TAG_USERDATA => SlotKind::Userdata(LocalHandle(nz)),
            TAG_THREAD => SlotKind::Thread(LocalHandle(nz)),
            TAG_CELL => SlotKind::Cell(LocalHandle(nz)),
            _ if self.0 == NIL_BITS => SlotKind::Nil,
            _ => SlotKind::Boolean(self.0 == TRUE_BITS),
        }
    }

    #[inline]
    pub(crate) const fn type_name(self) -> &'static str {
        if self.0 < TAGGED {
            return "number";
        }
        match (self.0 >> TAG_SHIFT) as u16 {
            TAG_STRING => "string",
            TAG_TABLE => "table",
            TAG_FUNCTION => "function",
            TAG_USERDATA => "userdata",
            TAG_THREAD => "thread",
            TAG_CELL => "cell",
            _ if self.0 == NIL_BITS => "nil",
            _ => "boolean",
        }
    }

    pub(crate) fn pointer_identity(self) -> String {
        let tag = match self.tag_u16() {
            TAG_STRING => 1,
            TAG_TABLE => 2,
            TAG_FUNCTION => 3,
            TAG_USERDATA => 4,
            TAG_THREAD => 5,
            _ => return "NULL".to_owned(),
        };
        luagee_core::base::format_object_identity(tag, self.0 & PAYLOAD_MASK)
    }

    /// Converts a host [`Value`] whose handles were already validated for this interpreter.
    /// Canonicalizes any NaN bit pattern so crafted doubles can never forge a tagged value.
    #[inline(always)]
    pub(crate) const fn from_validated(value: Value) -> SlotVal {
        match value {
            Value::Nil => SlotVal::NIL,
            Value::Boolean(b) => SlotVal::boolean(b),
            Value::Number(n) => SlotVal::canonical_number(n),
            Value::String(id) => SlotVal::string(id.to_local()),
            Value::Table(id) => SlotVal::table(id.to_local()),
            Value::Function(id) => SlotVal::function(id.to_local()),
            Value::Userdata(id) => SlotVal::userdata(id.to_local()),
            Value::Thread(id) => SlotVal::thread(id.to_local()),
        }
    }
}

/// A string on the heap. Strings are interned: two strings are equal exactly when their handles are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StrId(pub(crate) Handle);

impl StrId {
    #[inline(always)]
    pub(crate) const fn to_local(self) -> LocalHandle {
        self.0.to_local(TAG_STRING)
    }
}

/// A table on the heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TableId(pub(crate) Handle);

impl TableId {
    #[inline(always)]
    pub(crate) const fn to_local(self) -> LocalHandle {
        self.0.to_local(TAG_TABLE)
    }
}

/// A function (Lua or native) on the heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FuncId(pub(crate) Handle);

impl FuncId {
    #[inline(always)]
    pub(crate) const fn to_local(self) -> LocalHandle {
        self.0.to_local(TAG_FUNCTION)
    }
}

/// A userdata on the heap: a host value scripts see only through its metatable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UserdataId(pub(crate) Handle);

impl UserdataId {
    #[inline(always)]
    pub(crate) const fn to_local(self) -> LocalHandle {
        self.0.to_local(TAG_USERDATA)
    }
}

/// A coroutine on the heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThreadId(pub(crate) Handle);

impl ThreadId {
    #[inline(always)]
    pub(crate) const fn to_local(self) -> LocalHandle {
        self.0.to_local(TAG_THREAD)
    }
}

/// A Lua value.
///
/// Handles contain interpreter ownership, an index and a generation; a handle the host keeps beyond the call that gave it must be
/// pinned ([`Lua::pin`](crate::Lua::pin)), or the collector may take its object.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Value {
    /// `nil`.
    #[default]
    Nil,
    /// `true` or `false`.
    Boolean(bool),
    /// A double.
    Number(f64),
    /// A string.
    String(StrId),
    /// A table.
    Table(TableId),
    /// A function.
    Function(FuncId),
    /// A userdata.
    Userdata(UserdataId),
    /// A coroutine.
    Thread(ThreadId),
}

impl From<TableId> for Value {
    fn from(id: TableId) -> Self {
        Value::Table(id)
    }
}

impl From<StrId> for Value {
    fn from(id: StrId) -> Self {
        Value::String(id)
    }
}

impl From<FuncId> for Value {
    fn from(id: FuncId) -> Self {
        Value::Function(id)
    }
}

impl From<ThreadId> for Value {
    fn from(id: ThreadId) -> Self {
        Value::Thread(id)
    }
}

impl From<UserdataId> for Value {
    fn from(id: UserdataId) -> Self {
        Value::Userdata(id)
    }
}

impl Value {
    /// Lua's truth: everything but `nil` and `false`.
    #[must_use]
    #[inline]
    pub fn is_truthy(self) -> bool {
        !matches!(self, Value::Nil | Value::Boolean(false))
    }

    /// The name `type` gives.
    #[must_use]
    pub fn type_name(self) -> &'static str {
        match self {
            Value::Nil => "nil",
            Value::Boolean(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Table(_) => "table",
            Value::Function(_) => "function",
            Value::Userdata(_) => "userdata",
            Value::Thread(_) => "thread",
        }
    }
}

const _: () = assert!(std::mem::size_of::<LocalHandle>() == LOCAL_HANDLE_BYTES);
const _: () = assert!(std::mem::size_of::<Option<LocalHandle>>() == LOCAL_HANDLE_BYTES);
const _: () = assert!(std::mem::size_of::<SlotVal>() == 8);
const _: () = assert!(std::mem::size_of::<SlotVal>() == SLOT_BYTES);
const _: () = assert!(std::mem::size_of::<Handle>() == 16);
const _: () = assert!(std::mem::size_of::<Value>() <= 24);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    #[test]
    fn owner_counter_exhaustion_is_specific_and_does_not_wrap() {
        let counter = AtomicU64::new(u64::MAX - 1);
        assert_eq!(owner_from(&counter).expect("last identity"), u64::MAX - 1);
        let error = owner_from(&counter).expect_err("identity space exhausted");
        assert_eq!(error.to_string(), "interpreter identity space exhausted");
        assert!(matches!(error, Error::Runtime { .. }));
        assert_eq!(counter.load(Ordering::Relaxed), u64::MAX);
        assert!(owner_from(&counter).is_err());
        assert_eq!(counter.load(Ordering::Relaxed), u64::MAX);
    }

    #[test]
    fn nan_boxed_slotval_invariants_and_canonicalization() {
        assert_eq!(SlotVal::default(), SlotVal::NIL);
        assert!(SlotVal::NIL.is_nil());
        assert!(!SlotVal::NIL.is_truthy());
        assert!(!SlotVal::NIL.is_gc_object());
        assert!(!SlotVal::FALSE.is_truthy());
        assert!(!SlotVal::FALSE.is_gc_object());
        assert!(SlotVal::TRUE.is_truthy());
        assert!(!SlotVal::TRUE.is_gc_object());
        assert_eq!(SlotVal::boolean(false), SlotVal::FALSE);
        assert_eq!(SlotVal::boolean(true), SlotVal::TRUE);
        assert!(SlotVal::FALSE.same_type(SlotVal::TRUE));
        assert!(!SlotVal::NIL.same_type(SlotVal::FALSE));
        assert!(SlotVal::ZERO.is_truthy());
        assert!(!SlotVal::ZERO.is_gc_object());
        assert!(SlotVal::canonical_number(f64::NAN).is_truthy());
        assert!(SlotVal::ZERO.same_type(SlotVal::canonical_number(f64::NAN)));

        for &tag in &[
            TAG_STRING,
            TAG_TABLE,
            TAG_FUNCTION,
            TAG_USERDATA,
            TAG_THREAD,
            TAG_CELL,
        ] {
            let h = LocalHandle::new(tag, 1, 0);
            let sv = SlotVal(h.0.get());
            assert!(sv.is_gc_object(), "tag={tag:#x} must be GC object");
            assert!(sv.is_truthy(), "tag={tag:#x} must be truthy");
            assert!(!sv.is_nil(), "tag={tag:#x} must not be nil");
            assert!(!sv.is_number(), "tag={tag:#x} must not be number");
        }

        // IEEE-754 number equality semantics
        assert_eq!(SlotVal::number(0.0), SlotVal::number(-0.0));
        assert_ne!(
            SlotVal::canonical_number(f64::NAN),
            SlotVal::canonical_number(f64::NAN)
        );

        // Hostile NaN bit patterns spanning every tag and signaling NaN space
        let hostile_bits: &[u64] = &[
            0x7ff0_0000_0000_0001, // smallest +sNaN
            0x7ff7_ffff_ffff_ffff, // largest +sNaN
            0x7ff8_0000_0000_0000, // +qNaN
            0x7fff_ffff_ffff_ffff, // max +qNaN
            0xfff0_0000_0000_0001, // smallest -sNaN
            0xfff8_0000_0000_0000, // -qNaN
            0xfff8_1234_5678_9abc, // -qNaN with payload
            0xfff9_0000_0000_0000, // forged NIL
            0xfff9_0000_0000_0001, // forged FALSE
            0xfff9_0000_0000_0002, // forged TRUE
            0xfffa_0001_0000_0000, // forged String
            0xfffb_0001_0000_0000, // forged Table
            0xfffc_0001_0000_0000, // forged Function
            0xfffd_0001_0000_0000, // forged Userdata
            0xfffe_0001_0000_0000, // forged Thread
            0xffff_0001_0000_0000, // forged Cell
            0xffff_ffff_ffff_fffd, // forged TRUE
            0xffff_ffff_ffff_fffe, // forged FALSE
            0xffff_ffff_ffff_ffff, // forged NIL / all-ones NaN
        ];
        for &bits in hostile_bits {
            let slot = SlotVal::from_validated(Value::Number(f64::from_bits(bits)));
            assert!(slot.is_number(), "bits={bits:#018x} must stay a number");
            assert!(!slot.is_gc_object(), "bits={bits:#018x} must not be GC obj");
            assert_eq!(slot.type_name(), "number", "bits={bits:#018x}");
            assert_eq!(slot.raw_bits(), CANON_NAN_BITS, "bits={bits:#018x}");
            assert!(slot.as_number().is_some_and(f64::is_nan));
        }

        // Generation wraparound at 65536 (gen16 == 0, index == 0) stays nonzero and round-trips
        for &tag in &[
            TAG_STRING,
            TAG_TABLE,
            TAG_FUNCTION,
            TAG_USERDATA,
            TAG_THREAD,
            TAG_CELL,
        ] {
            let h = LocalHandle::new(tag, 65536, 0);
            assert_eq!(h.tag(), tag);
            assert_eq!(h.gen16(), 0);
            assert_eq!(h.index(), 0);
            let full = h.with_full_gen(65536, 42);
            assert_eq!(full.generation(), 65536);
            assert_eq!(full.index(), 0);
            assert_eq!(full.owner, 42);
        }
    }
}
