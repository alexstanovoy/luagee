//! What a Lua value is: a number, a boolean, nil, or a handle to an object on the interpreter's heap.
//!
//! Public host handles ([`Value`], [`StrId`], [`TableId`], ...) carry an `owner: u64` identity so cross-interpreter
//! handles are rejected at the API boundary. Inside the VM, registers, constants, cells and table slots use the
//! compact 16-byte [`SlotVal`] and 8-byte [`LocalHandle`] without redundant owner tags.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::Error;

/// Internal 8-byte object handle (generation in high 32 bits, arena slot index in low 32 bits).
/// Generations start at 1, so the packed `u64` is always nonzero and `Option<LocalHandle>` is 8 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct LocalHandle(pub(crate) NonZeroU64);

impl LocalHandle {
    #[inline(always)]
    pub(crate) fn new(generation: u32, index: u32) -> Self {
        let packed = (u64::from(generation) << 32) | u64::from(index);
        Self(NonZeroU64::new(packed).expect("generation is nonzero"))
    }

    #[inline(always)]
    pub(crate) fn raw(self) -> u64 {
        self.0.get()
    }

    #[inline(always)]
    pub(crate) fn index(self) -> u32 {
        self.0.get() as u32
    }

    #[inline(always)]
    pub(crate) fn generation(self) -> u32 {
        (self.0.get() >> 32) as u32
    }

    #[inline(always)]
    pub(crate) fn with_owner(self, owner: u64) -> Handle {
        Handle {
            local: self.0.get(),
            owner,
        }
    }
}

/// Interpreter ownership is host-only metadata; scripts hash and display only local slot indexes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Handle {
    pub(crate) local: u64,
    pub(crate) owner: u64,
}

impl Handle {
    #[inline(always)]
    pub(crate) fn index(self) -> u32 {
        self.local as u32
    }

    #[inline(always)]
    pub(crate) fn generation(self) -> u32 {
        (self.local >> 32) as u32
    }

    #[inline(always)]
    pub(crate) fn to_local(self) -> LocalHandle {
        LocalHandle(NonZeroU64::new(self.local).expect("validated handle has nonzero generation"))
    }
}

pub(crate) const LOCAL_HANDLE_BYTES: usize = 8;
pub(crate) const SLOT_BYTES: usize = 16;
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

/// Compact 16-byte internal VM value used in registers, stacks, constants, cells, and table slots.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C, u64)]
pub(crate) enum SlotVal {
    #[default]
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

impl SlotVal {
    #[inline(always)]
    pub(crate) fn is_nil(self) -> bool {
        matches!(self, SlotVal::Nil)
    }

    #[inline(always)]
    pub(crate) fn is_truthy(self) -> bool {
        !matches!(self, SlotVal::Nil | SlotVal::Boolean(false))
    }

    #[inline(always)]
    pub(crate) fn is_gc_object(self) -> bool {
        !matches!(
            self,
            SlotVal::Nil | SlotVal::Boolean(_) | SlotVal::Number(_)
        )
    }

    #[inline]
    pub(crate) fn type_name(self) -> &'static str {
        match self {
            SlotVal::Nil => "nil",
            SlotVal::Boolean(_) => "boolean",
            SlotVal::Number(_) => "number",
            SlotVal::String(_) => "string",
            SlotVal::Table(_) => "table",
            SlotVal::Function(_) => "function",
            SlotVal::Userdata(_) => "userdata",
            SlotVal::Thread(_) => "thread",
            SlotVal::Cell(_) => "cell",
        }
    }

    pub(crate) fn pointer_identity(self) -> String {
        let (tag, handle) = match self {
            SlotVal::String(id) => (1, id),
            SlotVal::Table(id) => (2, id),
            SlotVal::Function(id) => (3, id),
            SlotVal::Userdata(id) => (4, id),
            SlotVal::Thread(id) => (5, id),
            SlotVal::Nil | SlotVal::Boolean(_) | SlotVal::Number(_) | SlotVal::Cell(_) => {
                return "NULL".to_owned();
            }
        };
        luagee_core::base::format_object_identity(tag, handle.raw())
    }

    #[inline(always)]
    pub(crate) fn to_value(self, owner: u64) -> Value {
        match self {
            SlotVal::Nil => Value::Nil,
            SlotVal::Boolean(b) => Value::Boolean(b),
            SlotVal::Number(n) => Value::Number(n),
            SlotVal::String(id) => Value::String(StrId(id.with_owner(owner))),
            SlotVal::Table(id) => Value::Table(TableId(id.with_owner(owner))),
            SlotVal::Function(id) => Value::Function(FuncId(id.with_owner(owner))),
            SlotVal::Userdata(id) => Value::Userdata(UserdataId(id.with_owner(owner))),
            SlotVal::Thread(id) => Value::Thread(ThreadId(id.with_owner(owner))),
            SlotVal::Cell(_) => unreachable!("captured registers cannot leave the VM"),
        }
    }

    /// Converts a host [`Value`] whose handles were already validated for this interpreter.
    #[inline(always)]
    pub(crate) fn from_validated(value: Value) -> SlotVal {
        match value {
            Value::Nil => SlotVal::Nil,
            Value::Boolean(b) => SlotVal::Boolean(b),
            Value::Number(n) => SlotVal::Number(n),
            Value::String(id) => SlotVal::String(id.0.to_local()),
            Value::Table(id) => SlotVal::Table(id.0.to_local()),
            Value::Function(id) => SlotVal::Function(id.0.to_local()),
            Value::Userdata(id) => SlotVal::Userdata(id.0.to_local()),
            Value::Thread(id) => SlotVal::Thread(id.0.to_local()),
        }
    }
}

/// A string on the heap. Strings are interned: two strings are equal exactly when their handles are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StrId(pub(crate) Handle);

/// A table on the heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TableId(pub(crate) Handle);

/// A function (Lua or native) on the heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FuncId(pub(crate) Handle);

/// A userdata on the heap: a host value scripts see only through its metatable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UserdataId(pub(crate) Handle);

/// A coroutine on the heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThreadId(pub(crate) Handle);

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
}
