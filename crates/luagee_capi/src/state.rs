//! Core `lua_State` representation, virtual C-stack, GC rooting, userdata, and reentrant borrowing discipline.

use core::borrow::Borrow;
use core::cell::{Cell, RefCell};
use core::cmp::Ordering;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::panic::AssertUnwindSafe;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Once};

use luagee::{
    Args, Error, FuncId, Keys, Limit, Limits, Lua, LuaError, MathMode, StrId, TableId, ThreadId,
    Value, Vm,
};

use crate::types::{
    LUA_ENVIRONINDEX, LUA_ERRMEM, LUA_ERRRUN, LUA_GLOBALSINDEX, LUA_OK, LUA_REGISTRYINDEX,
    LUA_TBOOLEAN, LUA_TFUNCTION, LUA_TLIGHTUSERDATA, LUA_TNIL, LUA_TNUMBER, LUA_TSTRING,
    LUA_TTABLE, LUA_TTHREAD, LUA_TUSERDATA, LUA_YIELD, LUAI_MAXSTACK, lua_Alloc, lua_CFunction,
};

/// Maximum native C call nesting depth across `make_c_trampoline`, `lua_cpcall`, and `lua_load`
/// (matching `luagee::vm::MAX_NATIVE_DEPTH`).
pub(crate) const MAX_C_CALL_DEPTH: u32 = 200;

/// Maximum upvalues per C closure (matching Lua 5.1's `u8` upvalue count limit).
pub(crate) const MAX_C_UPVALUES: c_int = 255;

/// Resolves `(st, shared, tid)` from `unsafe { state_ref(L) }`, returning early when `L` is null.
macro_rules! try_state {
    ($state:expr, $ret:expr) => {
        match $state {
            Some((st, shared)) => (st, shared, $crate::state::thread_id_of(st, shared)),
            None => return $ret,
        }
    };
    ($state:expr) => {
        $crate::state::try_state!($state, ())
    };
}
pub(crate) use try_state;

/// Unwraps a `Result<T, LuaError>`, raising into `L` via `raise_vm_error` on failure.
macro_rules! vm_try {
    ($L:expr, $expr:expr) => {
        match $expr {
            Ok(val) => val,
            Err(err) => $crate::state::raise_vm_error($L, err),
        }
    };
}
pub(crate) use vm_try;

/// Pushes `val` onto `tid`'s stack or raises into `L` via `raise_vm_error`.
macro_rules! push_or_raise {
    ($L:expr, $shared:expr, $tid:expr, $val:expr) => {
        $crate::state::vm_try!($L, $shared.push_value($tid, $val))
    };
}
pub(crate) use push_or_raise;

struct LimitString {
    value: Value,
    sid: Option<StrId>,
    cstr: OwnedCStr,
}

const LIMIT_MEMORY: usize = 0;
const LIMIT_FUEL_CALL: usize = 1;
const LIMIT_FUEL_TICK: usize = 2;
const LIMIT_MODULE_SIZE: usize = 3;
const LIMIT_SCRIPTS_SIZE: usize = 4;
const LIMIT_MODULE_COUNT: usize = 5;
const LIMIT_FALLBACK: usize = 6;
const LIMIT_ERR_IN_ERR: usize = 7;

/// Pre-interned, permanently rooted error strings so limit exhaustion and error-handler failures
/// inside callbacks always report the true error without allocating or spending fuel.
pub(crate) struct LimitStrings([LimitString; 8]);

impl LimitStrings {
    fn intern_all(vm: &mut Vm) -> Result<Self, LuaError> {
        let specs: [(Vec<u8>, &[u8]); 8] = [
            (b"not enough memory".to_vec(), b"out of memory"),
            (
                Limit::FuelPerCall.to_string().into_bytes(),
                b"call fuel limit",
            ),
            (
                Limit::FuelPerTick.to_string().into_bytes(),
                b"tick fuel limit",
            ),
            (
                Limit::ModuleSize.to_string().into_bytes(),
                b"module too big",
            ),
            (
                Limit::ScriptsSize.to_string().into_bytes(),
                b"scripts too big",
            ),
            (Limit::ModuleCount.to_string().into_bytes(), b"module limit"),
            (b"execution limit exceeded".to_vec(), b"limit exceeded"),
            (b"error in error handling".to_vec(), b"handler error"),
        ];
        let mut entries = Vec::with_capacity(specs.len());
        for (full, short) in specs {
            let bytes = if full.len() <= vm.limits().string_length {
                full.as_slice()
            } else {
                short
            };
            let value = vm.new_string(bytes)?;
            let _ = vm.alloc_root(value)?;
            let sid = match value {
                Value::String(id) => Some(id),
                _ => None,
            };
            entries.push(LimitString {
                value,
                sid,
                cstr: OwnedCStr::from_bytes(bytes),
            });
        }
        Ok(Self(entries.try_into().ok().expect("8 limit strings")))
    }

    #[inline]
    pub(crate) fn memory(&self) -> Value {
        self.0[LIMIT_MEMORY].value
    }

    #[inline]
    pub(crate) fn err_in_err(&self) -> Value {
        self.0[LIMIT_ERR_IN_ERR].value
    }

    #[inline]
    pub(crate) fn for_limit(&self, limit: Limit) -> Value {
        let idx = match limit {
            Limit::Memory => LIMIT_MEMORY,
            Limit::FuelPerCall => LIMIT_FUEL_CALL,
            Limit::FuelPerTick => LIMIT_FUEL_TICK,
            Limit::ModuleSize => LIMIT_MODULE_SIZE,
            Limit::ScriptsSize => LIMIT_SCRIPTS_SIZE,
            Limit::ModuleCount => LIMIT_MODULE_COUNT,
            _ => LIMIT_FALLBACK,
        };
        self.0[idx].value
    }

    #[inline]
    pub(crate) fn lookup_cstr(&self, sid: StrId) -> Option<(*const c_char, usize)> {
        self.0
            .iter()
            .find(|entry| entry.sid == Some(sid))
            .map(|entry| (entry.cstr.as_c_ptr(), entry.cstr.byte_len()))
    }
}

/// Small stack headroom above `LUAI_MAXSTACK` reserved exclusively for pushing error/limit diagnostics
/// (matching Lua 5.1's `EXTRA_STACK`).
const EXTRA_STACK: usize = 16;

/// The slots and the C frames that a stack may keep allocated while it needs none.
const KEPT_SLOTS: usize = 16;
const KEPT_FRAMES: usize = 4;

/// What a coroutine with a `lua_State` counts against `Limits::memory` besides the values on its stack: the state, the
/// stack, and the most storage that the stack keeps while it is idle. The nodes of the maps that hold them are not
/// counted.
pub(crate) const THREAD_BYTES: usize = size_of::<lua_State>()
    + size_of::<ThreadCStack>()
    + KEPT_SLOTS * size_of::<StackSlot>()
    + KEPT_FRAMES * size_of::<CFrame>();

/// Default deterministic keys used when `lua_newstate` / `luaL_newstate` is called without explicit keys.
pub(crate) const DEFAULT_KEYS: Keys = Keys {
    hash: [0x243f_6a88_85a3_08d3, 0x1319_8a2e_0370_7344],
    random: 1,
};

/// Default limits for `luagee_capi`: `Limits::DEFAULT` with `MathMode::Deterministic`.
#[must_use]
pub(crate) const fn default_limits() -> Limits {
    Limits::DEFAULT.with_math_mode(MathMode::Deterministic)
}

/// Panic payload used by `lua_error` / `luaL_error` to unwind across C frames cleanly to the nearest
/// `catch_unwind` boundary (`c_closure_trampoline`, `lua_cpcall`, or `lua_load`).
pub(crate) struct LuaRaise {
    pub(crate) located: bool,
    pub(crate) tid: ThreadId,
}

/// Panic payload used when a `luagee::Limit` is hit inside a C callback so `luagee` receives `LuaError::Limit`
/// (uncatchable by Lua `pcall`) or `lua_cpcall` converts it into `LUA_ERRMEM`/`LUA_ERRRUN`.
pub(crate) struct LuaLimitRaise(pub(crate) Limit);

static PANIC_HOOK_INIT: Once = Once::new();

/// Installs a one-time panic hook wrapper that suppresses stderr output for internal `LuaRaise`/`LuaLimitRaise`
/// unwinds while preserving the previous hook verbatim for every real Rust panic.
fn ensure_panic_hook() {
    PANIC_HOOK_INIT.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if info.payload().is::<LuaRaise>() || info.payload().is::<LuaLimitRaise>() {
                return;
            }
            prev(info);
        }));
    });
}

/// 16-byte-aligned block backing `lua_newuserdata`, satisfying `max_align_t` on 32/64-bit platforms.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Align16([u8; 16]);

/// Full userdata payload managed by `luagee`'s GC.
///
/// Stores a raw heap pointer rather than exposing `&mut [u8]` references so C code may freely read/write the
/// userdata buffer while Rust inspects `self.ptr` via `userdata_ref`, avoiding any aliasing UB.
pub(crate) struct FullUserdata {
    ptr: *mut Align16,
    chunks: usize,
    pub(crate) byte_len: usize,
}

// SAFETY: `FullUserdata` has unique ownership of the `Box<[Align16]>` heap buffer pointed to by `self.ptr`
// and frees it exclusively in `Drop`; transferring ownership across threads is sound.
unsafe impl Send for FullUserdata {}

impl FullUserdata {
    /// Computes `(chunks, retained_bytes)` for `byte_len`, rejecting arithmetic or `isize::MAX` overflow
    /// before allocating any host memory.
    #[inline]
    pub(crate) fn checked_layout(byte_len: usize) -> Option<(usize, usize)> {
        let chunks = byte_len.checked_add(15)?.div_euclid(16).max(1);
        let retained_bytes = chunks.checked_mul(16)?;
        (retained_bytes <= isize::MAX as usize).then_some((chunks, retained_bytes))
    }

    pub(crate) fn new_with_chunks(byte_len: usize, chunks: usize) -> Self {
        let boxed: Box<[Align16]> = vec![Align16([0; 16]); chunks].into_boxed_slice();
        let ptr = Box::into_raw(boxed) as *mut Align16;
        Self {
            ptr,
            chunks,
            byte_len,
        }
    }

    #[inline]
    pub(crate) fn as_mut_ptr(&self) -> *mut c_void {
        self.ptr.cast::<c_void>()
    }
}

impl Drop for FullUserdata {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was produced by `Box::into_raw` for a slice of exactly `self.chunks` `Align16` items,
        // and `FullUserdata` has unique ownership of that allocation until `Drop`.
        unsafe {
            let slice_ptr = core::ptr::slice_from_raw_parts_mut(self.ptr, self.chunks);
            drop(Box::from_raw(slice_ptr));
        }
    }
}

/// Heap-allocated NUL-terminated C string stored via raw pointer (`Box::into_raw`) so moving the handle
/// into a `BTreeMap`/`BTreeSet` never retags or invalidates previously exported `*const c_char` pointers
/// under Rust's aliasing rules (Stacked Borrows / Tree Borrows).
pub(crate) struct OwnedCStr {
    ptr: *mut u8,
    /// Total allocation length including the trailing NUL byte (`>= 1`).
    len: usize,
}

impl OwnedCStr {
    pub(crate) fn from_bytes(bytes: &[u8]) -> Self {
        let mut buf = Vec::with_capacity(bytes.len() + 1);
        buf.extend_from_slice(bytes);
        buf.push(0);
        let boxed = buf.into_boxed_slice();
        let len = boxed.len();
        let ptr = Box::into_raw(boxed) as *mut u8;
        Self { ptr, len }
    }

    #[inline]
    pub(crate) fn as_c_ptr(&self) -> *const c_char {
        self.ptr.cast::<c_char>()
    }

    #[inline]
    pub(crate) fn byte_len(&self) -> usize {
        self.len - 1
    }

    #[inline]
    pub(crate) fn alloc_bytes(&self) -> usize {
        self.len
    }

    #[inline]
    pub(crate) fn as_bytes(&self) -> &[u8] {
        // SAFETY: `self.ptr` points to `self.len` immutable initialized bytes until `Drop`.
        unsafe { core::slice::from_raw_parts(self.ptr, self.len - 1) }
    }
}

impl Drop for OwnedCStr {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was created via `Box::into_raw` for a slice of exactly `self.len` bytes
            // and is uniquely owned here until `Drop`.
            unsafe {
                let slice_ptr = core::ptr::slice_from_raw_parts_mut(self.ptr, self.len);
                drop(Box::from_raw(slice_ptr));
            }
            self.ptr = core::ptr::null_mut();
        }
    }
}

impl Borrow<[u8]> for OwnedCStr {
    #[inline]
    fn borrow(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl PartialEq for OwnedCStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl Eq for OwnedCStr {}

impl PartialOrd for OwnedCStr {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OwnedCStr {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_bytes().cmp(other.as_bytes())
    }
}

/// Heap-allocated coroutine `lua_State` owned via raw pointer (`Box::into_raw`) so storing or looking up
/// coroutine handles never retags or invalidates previously handed-out `*mut lua_State` pointers.
pub(crate) struct OwnedStatePtr(*mut lua_State);

impl OwnedStatePtr {
    #[inline]
    fn new(state: lua_State) -> Self {
        Self(Box::into_raw(Box::new(state)))
    }

    #[inline]
    fn as_ptr(&self) -> *mut lua_State {
        self.0
    }
}

impl Drop for OwnedStatePtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was created via `Box::into_raw(Box::new(lua_State))` and uniquely owned here.
            unsafe {
                drop(Box::from_raw(self.0));
            }
            self.0 = core::ptr::null_mut();
        }
    }
}

/// Light userdata payload storing a raw pointer address (interned per-state by pointer value for Lua 5.1 equality).
pub(crate) struct LightUserdata(pub(crate) usize);

/// One slot on a thread's virtual C-API stack.
pub(crate) struct StackSlot {
    pub(crate) value: Value,
    /// O(1) GC root handle in `Vm::root_slots` (only allocated for GC heap objects).
    pub(crate) root: Option<luagee::RootId>,
}

impl StackSlot {
    pub(crate) fn primitive(value: Value) -> Self {
        Self { value, root: None }
    }
}

/// Active C call frame on a thread's virtual C-API stack.
pub(crate) struct CFrame {
    /// Start index in `ThreadCStack::slots` where index `1` of this C frame resides.
    pub(crate) base: usize,
    /// The executing C closure's `FuncId` (for `LUA_ENVIRONINDEX` and `lua_upvalueindex(i)`), if inside a callback.
    pub(crate) func: Option<FuncId>,
    /// Whether this C frame was entered directly from Lua (`make_c_trampoline`) and may legally `lua_yield`.
    /// False for top-level frames and `lua_cpcall` frames (which form a C-call boundary).
    pub(crate) allow_yield: bool,
    /// Set by `lua_yield(L, nresults)`.
    pub(crate) yielded: bool,
    pub(crate) yield_nresults: usize,
    /// Deduplicated NUL-terminated temporary C strings returned from `lua_getupvalue` / `lua_setupvalue` /
    /// coerced numeric pseudo-indices, kept alive for the duration of this C frame.
    pub(crate) temp_cstrs: BTreeSet<OwnedCStr>,
    /// Total allocated bytes currently held in `temp_cstrs` (subtracted from `SharedState::cstr_bytes` on pop).
    pub(crate) temp_cstrs_bytes: usize,
}

impl CFrame {
    pub(crate) fn new(base: usize, func: Option<FuncId>, allow_yield: bool) -> Self {
        Self {
            base,
            func,
            allow_yield,
            yielded: false,
            yield_nresults: 0,
            temp_cstrs: BTreeSet::new(),
            temp_cstrs_bytes: 0,
        }
    }
}

/// Gives back what `items` has allocated beyond `kept`. A script decides how much a coroutine's stack once held, and
/// for how long the coroutine stays. Only a half empty `kept` counts as idle, so few values that come and go do not
/// allocate each time.
fn shrink_idle<T>(items: &mut Vec<T>, kept: usize) {
    if items.capacity() > kept && items.len() <= kept / 2 {
        items.shrink_to(kept);
    }
}

/// Virtual C-API stack for one Lua thread (main thread or coroutine).
pub(crate) struct ThreadCStack {
    pub(crate) slots: Vec<StackSlot>,
    pub(crate) frames: Vec<CFrame>,
    /// Last status code for `lua_status` (`LUA_OK`, `LUA_YIELD`, `LUA_ERRRUN`, `LUA_ERRMEM`).
    pub(crate) status: c_int,
}

impl ThreadCStack {
    pub(crate) fn new() -> Self {
        Self {
            slots: Vec::new(),
            frames: vec![CFrame::new(0, None, false)],
            status: LUA_OK,
        }
    }

    #[inline]
    pub(crate) fn base(&self) -> usize {
        self.frames.last().map_or(0, |f| f.base)
    }

    #[inline]
    pub(crate) fn top(&self) -> usize {
        self.slots.len().saturating_sub(self.base())
    }

    /// Ends the innermost C frame and returns it with the slots it held.
    pub(crate) fn pop_frame(&mut self) -> (CFrame, Vec<StackSlot>) {
        let frame = self.frames.pop().expect("active C frame exists");
        shrink_idle(&mut self.frames, KEPT_FRAMES);
        let slots = self.take_slots(frame.base);
        (frame, slots)
    }

    /// Takes the slot at absolute index `pos` off the stack.
    pub(crate) fn take_slot(&mut self, pos: usize) -> StackSlot {
        let slot = self.slots.remove(pos);
        shrink_idle(&mut self.slots, KEPT_SLOTS);
        slot
    }

    /// Takes the innermost C frame's top slot off the stack, if the frame has any.
    pub(crate) fn pop_slot(&mut self) -> Option<StackSlot> {
        if self.slots.len() <= self.base() {
            return None;
        }
        let slot = self.slots.pop();
        shrink_idle(&mut self.slots, KEPT_SLOTS);
        slot
    }

    /// Takes the slots from absolute index `start` up off the stack.
    pub(crate) fn take_slots(&mut self, start: usize) -> Vec<StackSlot> {
        let slots = self.slots.drain(start..).collect();
        shrink_idle(&mut self.slots, KEPT_SLOTS);
        slots
    }

    /// Resolves a positive or negative stack index into an absolute index in `self.slots`.
    /// Returns `None` for invalid indices or pseudo-indices (`idx <= LUA_REGISTRYINDEX`).
    #[inline]
    pub(crate) fn resolve_slot(&self, idx: c_int) -> Option<usize> {
        let base = self.base();
        let top = self.top();
        if idx > 0 {
            let offset = (idx as usize).checked_sub(1)?;
            (offset < top).then(|| base + offset)
        } else if idx < 0 && idx > LUA_REGISTRYINDEX {
            let offset = idx.unsigned_abs() as usize;
            (offset <= top).then(|| self.slots.len() - offset)
        } else {
            None
        }
    }
}

/// Held while a C API function that may run code is at work on a thread. That code may drop the last reference to the
/// thread, whose `lua_State` the function still uses: no state is given back while one of these names its thread, or
/// while a C function has a frame on it.
#[must_use]
pub(crate) struct InUse<'a> {
    shared: &'a SharedState,
    tid: ThreadId,
}

impl Drop for InUse<'_> {
    fn drop(&mut self) {
        // Each is a local of a function that runs inside those which hold the others, so the last one goes first.
        let innermost = self.shared.at_work.borrow_mut().pop();
        debug_assert_eq!(innermost, Some(self.tid), "guards are dropped in order");
    }
}

/// Shared state owned by the main `lua_State` and referenced by all coroutine `lua_State` handles.
pub(crate) struct SharedState {
    /// Owned `luagee::Lua` heap allocation (`Box::into_raw`).
    /// ONLY dereferenced when `active_vm` is null (top-level C calls outside any active `HostFn`).
    lua: *mut Lua,
    /// Non-null while inside a `HostFn` callback invoked by `luagee`; points to the active `&mut Vm`.
    /// Whenever non-null, ALL C-API calls exclusively borrow `active_vm` and NEVER dereference `lua`.
    active_vm: Cell<*mut Vm>,
    /// Number of active `catch_unwind` boundaries (`c_closure_trampoline` / `lua_cpcall`).
    protected_depth: Cell<usize>,
    /// Number of active C call frames (`make_c_trampoline`, `lua_cpcall`, `lua_load`, `unprotected_panic`)
    /// holding references to `SharedState` (guards `lua_close` against reentrant UAF).
    in_c_call_depth: Cell<u32>,
    /// Re-entry guard preventing infinite recursion when a panic handler raises `lua_error`.
    in_panic: Cell<bool>,
    /// Set once `lua_close` begins teardown so reentrant `lua_close` from `__gc` is refused.
    closing: Cell<bool>,
    /// Fuel budget of the currently executing top-level call (used by `luagee_fuel_used` inside callbacks).
    active_call_budget: Cell<Option<u64>>,
    /// Main thread's `ThreadId`.
    pub(crate) main_thread: ThreadId,
    /// Pointer to the main `lua_State` (for `lua_tothread` / callbacks on main thread).
    pub(crate) main_state: Cell<*mut lua_State>,
    /// Registry table (`LUA_REGISTRYINDEX`), permanently rooted via `registry_root`.
    pub(crate) registry: TableId,
    /// Pre-interned, permanently rooted limit & error-handler diagnostic strings.
    pub(crate) limit_strs: LimitStrings,
    /// Optional panic handler registered via `lua_atpanic`.
    pub(crate) panicf: Cell<Option<lua_CFunction>>,
    /// Optional user allocator stored for `lua_getallocf`/`lua_setallocf`.
    pub(crate) allocf: Cell<Option<lua_Alloc>>,
    pub(crate) alloc_ud: Cell<*mut c_void>,
    /// Per-thread virtual C stacks (`main_thread` and all coroutine `ThreadId`s).
    pub(crate) stacks: RefCell<BTreeMap<ThreadId, ThreadCStack>>,
    /// Companion `lua_State` wrappers for coroutines (`OwnedStatePtr` gives each a stable raw address).
    pub(crate) thread_states: RefCell<BTreeMap<ThreadId, OwnedStatePtr>>,
    thread_states_prune_at: Cell<usize>,
    /// The threads that C API functions are at work on, the innermost last (see [`InUse`]).
    at_work: RefCell<Vec<ThreadId>>,
    /// Weak-via-generation-check intern map for light userdata pointer equality (`addr -> Value::Userdata`).
    pub(crate) light_ud: RefCell<BTreeMap<usize, Value>>,
    light_ud_prune_at: Cell<usize>,
    /// Map of C closures created via `lua_pushcclosure` (`FuncId -> lua_CFunction`), lazily pruned on GC.
    pub(crate) c_funcs: RefCell<BTreeMap<FuncId, lua_CFunction>>,
    c_funcs_prune_at: Cell<usize>,
    /// Weak-via-generation-check NUL-terminated C-string cache for live Lua `StrId`s (`lua_tolstring`).
    /// Pointers remain valid for as long as the Lua string stays alive in the VM (even after stack pops),
    /// and dead entries are lazily pruned once GC sweeps the string.
    pub(crate) str_cstrs: RefCell<BTreeMap<StrId, OwnedCStr>>,
    str_cstrs_prune_at: Cell<usize>,
    str_cstrs_bytes: Cell<usize>,
    str_cstrs_bytes_prune_at: Cell<usize>,
    /// State-scoped deduplicated NUL-terminated debug strings (e.g. `lua_getinfo` `ar->source`).
    pub(crate) debug_cstrs: RefCell<BTreeSet<OwnedCStr>>,
    /// Total live `StackSlot` count across all threads (enforced against `Limits::memory`).
    pub(crate) cstack_slots: Cell<usize>,
    /// Total host bytes cached in C-string buffers (`str_cstrs`, `temp_cstrs`, `debug_cstrs`; enforced against `Limits::memory`).
    pub(crate) cstr_bytes: Cell<usize>,
}

impl Drop for SharedState {
    fn drop(&mut self) {
        // Drop `Lua` FIRST while `SharedState` is still alive so any `HostFn` closures are destroyed before
        // `SharedState` memory is reclaimed.
        if !self.lua.is_null() {
            // SAFETY: `self.lua` was allocated via `Box::into_raw(Box::new(lua))` in `create_state`
            // and is only freed once here during `lua_close`.
            unsafe {
                drop(Box::from_raw(self.lua));
            }
            self.lua = core::ptr::null_mut();
        }
    }
}

/// Opaque Lua 5.1 thread / state handle passed across the C ABI.
#[repr(C)]
/// Opaque Lua 5.1 thread/interpreter handle passed across the C ABI.
///
/// Created by [`crate::lua_newstate`], [`crate::luaL_newstate`], [`crate::luagee_newstate_with_limits`],
/// or [`crate::lua_newthread`]. Main states must be destroyed once with [`crate::lua_close`];
/// coroutine thread handles remain valid until garbage-collected or until the main state is closed.
pub struct lua_State {
    pub(crate) shared: *const SharedState,
    /// `None` for the main thread, `Some(tid)` for a coroutine thread.
    pub(crate) thread: Option<ThreadId>,
    /// `true` only for the owning main `lua_State` created by `lua_newstate` / `luagee_newstate_with_limits`.
    pub(crate) is_main: bool,
}

/// RAII guard restoring `active_vm`, `protected_depth`, and `active_call_budget` on normal exit or unwind.
struct CallbackGuard<'a> {
    shared: &'a SharedState,
    prev_vm: *mut Vm,
}

impl<'a> CallbackGuard<'a> {
    /// Until the guard goes, `vm` may only be reached through `shared`.
    fn enter(shared: &'a SharedState, vm: &mut Vm) -> Self {
        shared
            .protected_depth
            .set(shared.protected_depth.get().saturating_add(1));
        Self {
            shared,
            prev_vm: shared.active_vm.replace(core::ptr::from_mut(vm)),
        }
    }
}

impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        self.shared.active_vm.set(self.prev_vm);
        self.shared
            .protected_depth
            .set(self.shared.protected_depth.get().saturating_sub(1));
    }
}

/// RAII guard for `lua_cpcall` incrementing/decrementing `protected_depth`.
pub(crate) struct ProtectedGuard<'a> {
    shared: &'a SharedState,
}

impl<'a> ProtectedGuard<'a> {
    pub(crate) fn enter(shared: &'a SharedState) -> Self {
        shared
            .protected_depth
            .set(shared.protected_depth.get().saturating_add(1));
        Self { shared }
    }
}

impl Drop for ProtectedGuard<'_> {
    fn drop(&mut self) {
        self.shared
            .protected_depth
            .set(self.shared.protected_depth.get().saturating_sub(1));
    }
}

/// RAII guard tracking active C calls (`make_c_trampoline`, `lua_cpcall`, `lua_load`, `unprotected_panic`)
/// so `lua_close` refuses to free `SharedState` while a C frame still borrows it.
pub(crate) struct CCallGuard<'a> {
    shared: &'a SharedState,
}

impl<'a> CCallGuard<'a> {
    #[inline]
    pub(crate) fn enter(shared: &'a SharedState) -> Self {
        shared
            .in_c_call_depth
            .set(shared.in_c_call_depth.get().saturating_add(1));
        Self { shared }
    }
}

impl Drop for CCallGuard<'_> {
    fn drop(&mut self) {
        self.shared
            .in_c_call_depth
            .set(self.shared.in_c_call_depth.get().saturating_sub(1));
    }
}

/// RAII guard tracking the top-level call fuel budget for `luagee_fuel_used`.
struct CallBudgetGuard<'a> {
    shared: &'a SharedState,
    prev: Option<u64>,
}

impl Drop for CallBudgetGuard<'_> {
    fn drop(&mut self) {
        self.shared.active_call_budget.set(self.prev);
    }
}

/// Checks `L` for null and returns a shared reference to `lua_State` and `SharedState`.
///
/// # Safety
/// If `L` is non-null, it must point to a live `lua_State` created by this library and not yet closed.
#[inline]
pub(crate) unsafe fn state_ref<'a>(L: *mut lua_State) -> Option<(&'a lua_State, &'a SharedState)> {
    if L.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees non-null `L` points to a live `lua_State` whose `shared` points to a live `SharedState`.
    let st = unsafe { &*L };
    if st.shared.is_null() {
        return None;
    }
    let shared = unsafe { &*st.shared };
    Some((st, shared))
}

#[inline]
pub(crate) fn thread_id_of(st: &lua_State, shared: &SharedState) -> ThreadId {
    st.thread.unwrap_or(shared.main_thread)
}

#[inline]
pub(crate) fn is_gc_value(value: Value) -> bool {
    !matches!(value, Value::Nil | Value::Boolean(_) | Value::Number(_))
}

/// Creates a new `lua_State` with the given `Limits` and `Keys` (empty globals, no stdlibs open yet).
pub(crate) fn create_state(
    limits: Limits,
    keys: Keys,
    allocf: Option<lua_Alloc>,
    alloc_ud: *mut c_void,
) -> *mut lua_State {
    ensure_panic_hook();
    let Ok(mut lua) = Lua::new_empty(limits, keys) else {
        return core::ptr::null_mut();
    };
    let setup = lua.with_host_op(|vm| {
        let main_thread = vm.main_thread();
        let registry = vm.new_table()?;
        let _reg_root = vm.alloc_root(Value::Table(registry))?;
        let limit_strs = LimitStrings::intern_all(vm)?;
        Ok((main_thread, registry, limit_strs))
    });
    let Ok((main_thread, registry, limit_strs)) = setup else {
        return core::ptr::null_mut();
    };

    let lua_raw = Box::into_raw(Box::new(lua));
    let mut stacks = BTreeMap::new();
    stacks.insert(main_thread, ThreadCStack::new());

    let shared = Box::new(SharedState {
        lua: lua_raw,
        active_vm: Cell::new(core::ptr::null_mut()),
        protected_depth: Cell::new(0),
        in_c_call_depth: Cell::new(0),
        in_panic: Cell::new(false),
        closing: Cell::new(false),
        active_call_budget: Cell::new(None),
        main_thread,
        main_state: Cell::new(core::ptr::null_mut()),
        registry,
        limit_strs,
        panicf: Cell::new(None),
        allocf: Cell::new(allocf),
        alloc_ud: Cell::new(alloc_ud),
        stacks: RefCell::new(stacks),
        thread_states: RefCell::new(BTreeMap::new()),
        thread_states_prune_at: Cell::new(64),
        at_work: RefCell::new(Vec::new()),
        light_ud: RefCell::new(BTreeMap::new()),
        light_ud_prune_at: Cell::new(256),
        c_funcs: RefCell::new(BTreeMap::new()),
        c_funcs_prune_at: Cell::new(256),
        str_cstrs: RefCell::new(BTreeMap::new()),
        str_cstrs_prune_at: Cell::new(256),
        str_cstrs_bytes: Cell::new(0),
        str_cstrs_bytes_prune_at: Cell::new(64 * 1024),
        debug_cstrs: RefCell::new(BTreeSet::new()),
        cstack_slots: Cell::new(0),
        cstr_bytes: Cell::new(0),
    });
    let shared_raw = Box::into_raw(shared) as *const SharedState;
    let state = Box::new(lua_State {
        shared: shared_raw,
        thread: None,
        is_main: true,
    });
    let state_raw = Box::into_raw(state);
    // SAFETY: `shared_raw` was just allocated by `Box::into_raw` and is valid.
    unsafe {
        (*shared_raw).main_state.set(state_raw);
    }
    state_raw
}

/// Closes a main `lua_State` and frees all associated resources.
///
/// # Safety
/// `L` must be null or a valid main `lua_State` not previously closed.
pub(crate) unsafe fn close_state(L: *mut lua_State) {
    if L.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `L` is a live `lua_State`.
    let (is_main, shared_ptr) = unsafe { ((*L).is_main, (*L).shared) };
    if !is_main {
        return;
    }
    if !shared_ptr.is_null() {
        // SAFETY: `shared_ptr` points to live `SharedState`. Refuse to free while a `HostFn`,
        // `lua_cpcall`, `lua_load` reader, `unprotected_panic`, or outer `lua_close` is active
        // (freeing `SharedState` while any C frame still borrows it would cause heap use-after-free).
        let shared = unsafe { &*shared_ptr };
        if !shared.active_vm.get().is_null()
            || shared.in_c_call_depth.get() > 0
            || shared.closing.get()
        {
            return;
        }
        shared.closing.set(true);
        // Run all remaining userdata `__gc` finalizers in reverse creation order BEFORE tearing down state.
        // `SharedState` and `L` remain fully valid while C and Lua finalizers execute under bounded fuel.
        if !shared.lua.is_null() {
            // SAFETY: `active_vm` is null (verified above), so `shared.lua` has no active borrow.
            let lua = unsafe { &mut *shared.lua };
            let limits = lua.limits();
            let _guard = CallBudgetGuard {
                shared,
                prev: shared
                    .active_call_budget
                    .replace(Some(limits.fuel_per_call)),
            };
            let _ = lua.close();
        }
    }
    // SAFETY: `L` is an owning main `lua_State` created by `Box::into_raw` in `create_state`.
    let state = unsafe { Box::from_raw(L) };
    if !state.shared.is_null() {
        // SAFETY: `state.shared` was allocated via `Box::into_raw` in `create_state` and uniquely owned by main `L`.
        unsafe {
            drop(Box::from_raw(state.shared as *mut SharedState));
        }
    }
}

impl SharedState {
    #[inline]
    pub(crate) fn in_callback(&self) -> bool {
        !self.active_vm.get().is_null()
    }

    #[inline]
    pub(crate) fn in_c_call_depth(&self) -> u32 {
        self.in_c_call_depth.get()
    }

    #[inline]
    pub(crate) fn add_cstack_slots(&self, n: usize) {
        self.cstack_slots
            .set(self.cstack_slots.get().saturating_add(n));
    }

    #[inline]
    pub(crate) fn sub_cstack_slots(&self, n: usize) {
        self.cstack_slots
            .set(self.cstack_slots.get().saturating_sub(n));
    }

    #[inline]
    pub(crate) fn add_cstr_bytes(&self, n: usize) {
        self.cstr_bytes.set(self.cstr_bytes.get().saturating_add(n));
    }

    #[inline]
    pub(crate) fn sub_cstr_bytes(&self, n: usize) {
        self.cstr_bytes.set(self.cstr_bytes.get().saturating_sub(n));
    }

    /// Total C-API host-side accounted bytes (virtual stack slots + cached C strings + coroutines' states).
    #[inline]
    pub(crate) fn capi_memory_used(&self) -> usize {
        let states = self.thread_states.borrow().len();
        self.cstack_slots
            .get()
            .saturating_mul(core::mem::size_of::<StackSlot>())
            .saturating_add(self.cstr_bytes.get())
            .saturating_add(states.saturating_mul(THREAD_BYTES))
    }

    /// Remaining C-API host-memory headroom (`ceiling - vm_memory - capi_bytes`).
    pub(crate) fn capi_memory_headroom(&self) -> usize {
        self.with_vm_ref(|vm| self.headroom_beside(vm))
    }

    #[inline]
    fn headroom_beside(&self, vm: &Vm) -> usize {
        let cap = vm.limits().memory;
        let ceiling = cap.saturating_add(cap / 4);
        ceiling.saturating_sub(vm.memory().saturating_add(self.capi_memory_used()))
    }

    /// Whether `bytes` more of C-API host storage fit, once what collected strings and coroutines left is given back.
    /// Asked for a function at work on `tid`.
    #[inline]
    pub(crate) fn has_room(&self, tid: ThreadId, bytes: usize) -> bool {
        bytes == 0 || bytes <= self.capi_memory_headroom() || self.has_room_once_pruned(tid, bytes)
    }

    #[cold]
    fn has_room_once_pruned(&self, tid: ThreadId, bytes: usize) -> bool {
        let _in_use = self.in_use(tid);
        self.prune_str_cstrs();
        self.prune_dead_threads();
        bytes <= self.capi_memory_headroom()
    }

    /// Collects garbage, without running finalizers, for a function that found no room.
    ///
    /// What made the garbage paid for its collection. But a script whose live values are near the limit could have one
    /// that frees next to nothing with each call of C, so each of those costs the running call fuel by the bytes that
    /// stay. For small objects that is about what `collectgarbage()` costs, and for large strings it is more: the
    /// interpreter does not say how many objects it went through. It is not refused instead: `lua_pushnumber` and others
    /// like it cannot raise, and the C function would go on without the value.
    #[cold]
    fn collect_for_room(&self) -> Result<(), LuaError> {
        let in_callback = self.in_callback();
        self.with_vm_host(|vm| {
            let before = vm.memory();
            let collected = vm.gc_collect_without_finalizers();
            let kept = vm.memory();
            if in_callback && before.saturating_sub(kept) < kept / 16 {
                // Where less is left, the script ends as soon as it goes on. The C function still gets its room.
                let _ = vm.charge_fuel((kept / 128) as u64);
            }
            collected
        })
    }

    /// Checks whether `extra_bytes` of C-API host storage fits within `Limits::memory` ceiling,
    /// running one non-finalizer GC cycle on first failure before returning `Limit::Memory`.
    #[inline]
    pub(crate) fn check_capi_memory(
        &self,
        tid: ThreadId,
        extra_bytes: usize,
    ) -> Result<(), LuaError> {
        if self.has_room(tid, extra_bytes) {
            return Ok(());
        }
        self.collect_for_room()?;
        if self.has_room(tid, extra_bytes) {
            Ok(())
        } else {
            Err(LuaError::Limit(Limit::Memory))
        }
    }

    /// Verifies that pushing `extra` stack slots onto thread `tid` stays within both `LUAI_MAXSTACK`
    /// and `Limits::memory`.
    pub(crate) fn check_stack_grow(&self, tid: ThreadId, extra: usize) -> Result<(), LuaError> {
        if extra == 0 {
            return Ok(());
        }
        let cur = self.stacks.borrow().get(&tid).map_or(0, |s| s.slots.len());
        if cur
            .checked_add(extra)
            .is_none_or(|total| total > LUAI_MAXSTACK)
        {
            return Err(LuaError::Limit(Limit::Memory));
        }
        let extra_bytes = extra
            .checked_mul(core::mem::size_of::<StackSlot>())
            .ok_or(LuaError::Limit(Limit::Memory))?;
        self.check_capi_memory(tid, extra_bytes)
    }

    /// Runs a read-only closure against `&Vm` without violating aliasing rules at any reentrancy depth.
    pub(crate) fn with_vm_ref<T>(&self, f: impl FnOnce(&Vm) -> T) -> T {
        let active = self.active_vm.get();
        if !active.is_null() {
            // SAFETY: While `active_vm` is non-null, it points to the unique active `&mut Vm` passed to the
            // innermost `HostFn`; no other `&mut Vm` exists during this short call.
            let vm = unsafe { &*active };
            f(vm)
        } else {
            // SAFETY: `active_vm` is null (top level), so `self.lua` is unborrowed and live.
            let lua = unsafe { &mut *self.lua };
            f(lua.vm())
        }
    }

    /// Runs a trusted host setup/allocation operation (unmetered for fuel at top level; uses active budget inside callbacks).
    pub(crate) fn with_vm_host<T>(
        &self,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        let active = self.active_vm.get();
        if !active.is_null() {
            // SAFETY: Derived exclusively from the active `HostFn`'s `&mut Vm`, dropped before returning.
            let vm = unsafe { &mut *active };
            f(vm)
        } else {
            // SAFETY: `active_vm` is null (top level), so `self.lua` is unborrowed and live.
            let lua = unsafe { &mut *self.lua };
            // Run unmetered on `Lua`'s `Vm` so setup operations don't burn tick fuel, while still enforcing
            // memory/string limits and keeping raw `LuaError` intact.
            let mut result_slot: Option<Result<T, LuaError>> = None;
            let _ = lua.with_host_op(|vm| {
                result_slot = Some(f(vm));
                Ok(())
            });
            match result_slot {
                Some(res) => res,
                None => Err(lua.vm().error("interpreter retired")),
            }
        }
    }

    /// Runs an allocating host operation; on `Limit::Memory`, runs a mark-and-sweep cycle (without running
    /// arbitrary Lua finalizers mid-allocation) and retries once. Callers must keep all `Value`s rooted.
    pub(crate) fn with_vm_alloc<T>(
        &self,
        mut f: impl FnMut(&mut Vm) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        match self.with_vm_host(&mut f) {
            Err(LuaError::Limit(Limit::Memory)) => {
                self.collect_for_room()?;
                self.with_vm_host(f)
            }
            other => other,
        }
    }

    fn run_top_level_budget<T>(&self, lua: &mut Lua, f: impl FnOnce(&mut Lua) -> T) -> T {
        let limits = lua.limits();
        let budget = limits.fuel_per_call.min(lua.tick_fuel_left());
        let _guard = CallBudgetGuard {
            shared: self,
            prev: self.active_call_budget.replace(Some(budget)),
        };
        f(lua)
    }

    fn run_protected_op<T>(
        &self,
        on_vm: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
        on_lua: impl FnOnce(&mut Lua) -> (Result<T, Error>, u64),
        on_err: impl FnOnce(Value) -> T,
    ) -> Result<T, Limit> {
        let active = self.active_vm.get();
        if !active.is_null() {
            // SAFETY: Derived exclusively from the active `HostFn`'s `&mut Vm`.
            let vm = unsafe { &mut *active };
            match on_vm(vm) {
                Ok(out) => Ok(out),
                Err(LuaError::Limit(lim)) => Err(lim),
                Err(LuaError::Runtime(thrown)) => Ok(on_err(thrown.value)),
                Err(error) => Ok(on_err(self.host_error_value(&error.to_string()))),
            }
        } else {
            // SAFETY: `active_vm` is null (top level), so `self.lua` is unborrowed and live.
            let lua = unsafe { &mut *self.lua };
            let (res, _spent) = self.run_top_level_budget(lua, on_lua);
            match res {
                Ok(out) => Ok(out),
                Err(Error::Limit(lim)) => Err(lim),
                Err(err) => {
                    let msg = lua
                        .with_host_op(|vm| vm.new_string(err.to_string().as_bytes()))
                        .unwrap_or(self.limit_strs.memory());
                    Ok(on_err(msg))
                }
            }
        }
    }

    /// Keeps the `lua_State` of `tid` until the guard is dropped.
    pub(crate) fn in_use(&self, tid: ThreadId) -> InUse<'_> {
        self.at_work.borrow_mut().push(tid);
        InUse { shared: self, tid }
    }

    /// Sets whether the innermost C function on `tid` may yield, and returns whether it might before.
    pub(crate) fn set_allow_yield(&self, tid: ThreadId, allowed: bool) -> bool {
        let mut stacks = self.stacks.borrow_mut();
        let frame = stacks.get_mut(&tid).and_then(|s| s.frames.last_mut());
        frame.is_some_and(|f| core::mem::replace(&mut f.allow_yield, allowed))
    }

    /// Runs a potentially Lua-executing operation (metamethods, `lua_call`, etc.) for a function at work on `tid`,
    /// under call+tick fuel at top level, or under the active call's budget inside a callback.
    pub(crate) fn with_vm_call<T>(
        &self,
        tid: ThreadId,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        let _in_use = self.in_use(tid);
        let active = self.active_vm.get();
        if !active.is_null() {
            // SAFETY: Derived exclusively from the active `HostFn`'s `&mut Vm`.
            let vm = unsafe { &mut *active };
            f(vm)
        } else {
            // SAFETY: `active_vm` is null (top level), so `self.lua` is unborrowed and live.
            let lua = unsafe { &mut *self.lua };
            let mut outcome: Option<Result<T, LuaError>> = None;
            let (outer, _spent) = self.run_top_level_budget(lua, |lua| {
                lua.with_call_budget(|vm| {
                    let res = f(vm);
                    match res {
                        Ok(v) => {
                            outcome = Some(Ok(v));
                            Ok(())
                        }
                        Err(e) => {
                            let propagated = match &e {
                                LuaError::Limit(lim) => Some(LuaError::Limit(*lim)),
                                _ => None,
                            };
                            outcome = Some(Err(e));
                            match propagated {
                                Some(lim) => Err(lim),
                                None => Ok(()),
                            }
                        }
                    }
                })
            });
            match outcome {
                Some(res) => res,
                None => match outer {
                    Err(Error::Limit(lim)) => Err(LuaError::Limit(lim)),
                    Err(err) => Err(lua.vm().error(err.to_string().as_bytes())),
                    Ok(()) => Err(lua.vm().error("internal call error")),
                },
            }
        }
    }

    /// Executes a protected call with optional error handler for a function at work on `tid`, at top level or inside
    /// a callback.
    pub(crate) fn do_pcall(
        &self,
        tid: ThreadId,
        func: Value,
        args: &[Value],
        handler: Value,
    ) -> Result<luagee::PcallOutcome, Limit> {
        let _in_use = self.in_use(tid);
        self.run_protected_op(
            |vm| vm.pcall_with_handler(func, args, handler),
            |lua| lua.pcall_with_handler(func, args, handler),
            luagee::PcallOutcome::Err,
        )
    }

    /// Resumes coroutine `thread` at top level or inside a callback.
    pub(crate) fn do_resume(
        &self,
        thread: ThreadId,
        func: Option<Value>,
        args: &[Value],
    ) -> Result<luagee::ResumeOutcome, Limit> {
        let _in_use = self.in_use(thread);
        self.run_protected_op(
            |vm| vm.resume_thread(thread, func, args),
            |lua| lua.resume_thread(thread, func, args),
            luagee::ResumeOutcome::Error,
        )
    }

    /// Runs `f` with mutable access to `&mut Lua` when at top level (`None` when inside a callback).
    pub(crate) fn with_top_level_lua<T>(&self, f: impl FnOnce(&mut Lua) -> T) -> Option<T> {
        if self.active_vm.get().is_null() {
            // SAFETY: `active_vm` is null so `self.lua` has no active borrow; the borrow ends before returning.
            Some(f(unsafe { &mut *self.lua }))
        } else {
            None
        }
    }

    /// Allocates a root slot for `value` if it is a GC object.
    pub(crate) fn root_value(&self, value: Value) -> Result<Option<luagee::RootId>, LuaError> {
        if !is_gc_value(value) {
            return Ok(None);
        }
        self.with_vm_host(|vm| vm.alloc_root(value)).map(Some)
    }

    /// Frees a root slot if present.
    pub(crate) fn unroot_slot(&self, root: Option<luagee::RootId>) {
        if let Some(id) = root {
            let _ = self.with_vm_host(|vm| {
                vm.free_root(id);
                Ok(())
            });
        }
    }

    /// Frees all root slots for a drained list of `StackSlot`s.
    pub(crate) fn unroot_slots(&self, slots: impl IntoIterator<Item = StackSlot>) {
        let ids: Vec<_> = slots.into_iter().filter_map(|s| s.root).collect();
        if !ids.is_empty() {
            let _ = self.with_vm_host(|vm| {
                for id in ids {
                    vm.free_root(id);
                }
                Ok(())
            });
        }
    }

    fn free_slot_roots(vm: &mut Vm, slots: impl IntoIterator<Item = StackSlot>) {
        for slot in slots {
            if let Some(id) = slot.root {
                vm.free_root(id);
            }
        }
    }

    /// Pushes `value` onto thread `tid`'s virtual C-stack, rooting GC values and enforcing
    /// `LUAI_MAXSTACK` and `Limits::memory`.
    ///
    /// Roots `value` BEFORE any GC-capable memory check so an unrooted handle can never be collected.
    pub(crate) fn push_value(&self, tid: ThreadId, value: Value) -> Result<(), LuaError> {
        let cur = self.stacks.borrow().get(&tid).map_or(0, |s| s.slots.len());
        if cur >= LUAI_MAXSTACK {
            return Err(LuaError::Limit(Limit::Memory));
        }
        let root = self.root_value(value)?;
        if let Err(err) = self.check_capi_memory(tid, core::mem::size_of::<StackSlot>()) {
            self.unroot_slot(root);
            return Err(err);
        }
        let mut stacks = self.stacks.borrow_mut();
        let stack = stacks.entry(tid).or_insert_with(ThreadCStack::new);
        stack.slots.push(StackSlot { value, root });
        drop(stacks);
        self.add_cstack_slots(1);
        Ok(())
    }

    /// Atomically pushes two values onto thread `tid`'s virtual C-stack, rooting BOTH values BEFORE
    /// any GC-capable memory check so weak-table entries (e.g. from `lua_next`) cannot be collected
    /// between pushing the key and pushing the value.
    pub(crate) fn push_two_values(
        &self,
        tid: ThreadId,
        first: Value,
        second: Value,
    ) -> Result<(), LuaError> {
        let cur = self.stacks.borrow().get(&tid).map_or(0, |s| s.slots.len());
        if cur.checked_add(2).is_none_or(|total| total > LUAI_MAXSTACK) {
            return Err(LuaError::Limit(Limit::Memory));
        }
        let root1 = self.root_value(first)?;
        let root2 = match self.root_value(second) {
            Ok(r) => r,
            Err(err) => {
                self.unroot_slot(root1);
                return Err(err);
            }
        };
        let extra_bytes = core::mem::size_of::<StackSlot>().saturating_mul(2);
        if let Err(err) = self.check_capi_memory(tid, extra_bytes) {
            self.unroot_slot(root1);
            self.unroot_slot(root2);
            return Err(err);
        }
        let mut stacks = self.stacks.borrow_mut();
        let stack = stacks.entry(tid).or_insert_with(ThreadCStack::new);
        stack.slots.push(StackSlot {
            value: first,
            root: root1,
        });
        stack.slots.push(StackSlot {
            value: second,
            root: root2,
        });
        drop(stacks);
        self.add_cstack_slots(2);
        Ok(())
    }

    /// Puts an error's value on top of thread `tid`'s stack whether that is full or not: in the reserved `EXTRA_STACK`
    /// headroom, or in place of the last value there.
    fn push_error_slot(&self, tid: ThreadId, slot: StackSlot) {
        let mut stacks = self.stacks.borrow_mut();
        let stack = stacks.entry(tid).or_insert_with(ThreadCStack::new);
        if stack.slots.len() < LUAI_MAXSTACK + EXTRA_STACK {
            stack.slots.push(slot);
            drop(stacks);
            self.add_cstack_slots(1);
        } else if let Some(last) = stack.slots.last_mut() {
            let replaced = core::mem::replace(last, slot);
            drop(stacks);
            self.unroot_slot(replaced.root);
        }
    }

    /// Leaves an error's `value` on top of thread `tid`'s stack, be that full or not, and returns the status to answer
    /// with: `status`, or `LUA_ERRMEM` with its message where there is no memory to keep the value.
    pub(crate) fn push_error(&self, tid: ThreadId, value: Value, status: c_int) -> c_int {
        match self.root_value(value) {
            Ok(root) => {
                self.push_error_slot(tid, StackSlot { value, root });
                status
            }
            Err(_) => {
                self.push_oom_string(tid);
                LUA_ERRMEM
            }
        }
    }

    /// The same for an error that only has a message.
    pub(crate) fn push_host_error(&self, tid: ThreadId, message: &str, status: c_int) -> c_int {
        match self.with_vm_host(|vm| vm.new_string(message.as_bytes())) {
            Ok(value) => self.push_error(tid, value, status),
            Err(_) => {
                self.push_oom_string(tid);
                LUA_ERRMEM
            }
        }
    }

    /// The same for an error of the interpreter, which has its own status.
    pub(crate) fn push_vm_error(&self, tid: ThreadId, error: LuaError) -> c_int {
        match error {
            LuaError::Runtime(thrown) => self.push_error(tid, thrown.value, LUA_ERRRUN),
            LuaError::Limit(limit) => {
                self.push_limit_message(tid, limit);
                limit_to_status(limit)
            }
            error => self.push_host_error(tid, &error.to_string(), LUA_ERRRUN),
        }
    }

    fn host_error_value(&self, message: &str) -> Value {
        self.with_vm_host(|vm| vm.new_string(message.as_bytes()))
            .unwrap_or_else(|_| self.limit_strs.memory())
    }

    /// Pushes `"not enough memory"` without allocating or spending fuel.
    pub(crate) fn push_oom_string(&self, tid: ThreadId) {
        self.push_error_slot(tid, StackSlot::primitive(self.limit_strs.memory()));
    }

    /// Pushes `"error in error handling"` without allocating or spending fuel.
    pub(crate) fn push_err_in_err(&self, tid: ThreadId) {
        self.push_error_slot(tid, StackSlot::primitive(self.limit_strs.err_in_err()));
    }

    /// Pushes the pre-interned diagnostic string for `limit` onto thread `tid`'s stack
    /// without allocating or spending fuel (so fuel exhaustion never misreports OOM).
    pub(crate) fn push_limit_message(&self, tid: ThreadId, limit: Limit) {
        self.push_error_slot(tid, StackSlot::primitive(self.limit_strs.for_limit(limit)));
    }

    /// Pops top value from thread `tid`'s current frame, freeing its root slot.
    pub(crate) fn pop_value(&self, tid: ThreadId) -> Option<Value> {
        let popped = self.stacks.borrow_mut().get_mut(&tid)?.pop_slot()?;
        let val = popped.value;
        self.sub_cstack_slots(1);
        self.unroot_slot(popped.root);
        Some(val)
    }

    /// Peeks the top `n` values from thread `tid`'s current frame (in bottom-to-top order) WITHOUT popping or
    /// unrooting them, so values stay GC-rooted across a VM call.
    pub(crate) fn peek_top_n(&self, tid: ThreadId, n: usize) -> Vec<Value> {
        let stacks = self.stacks.borrow();
        let Some(stack) = stacks.get(&tid) else {
            return Vec::new();
        };
        let avail = stack.top();
        let take = n.min(avail);
        let start = stack.slots.len() - take;
        stack.slots[start..].iter().map(|s| s.value).collect()
    }

    /// Pops top `n` values from thread `tid`'s current frame (in bottom-to-top order), freeing their roots.
    pub(crate) fn pop_n_values(&self, tid: ThreadId, n: usize) -> Vec<Value> {
        let drained: Vec<StackSlot> = {
            let mut stacks = self.stacks.borrow_mut();
            let Some(stack) = stacks.get_mut(&tid) else {
                return Vec::new();
            };
            let base = stack.base();
            let avail = stack.slots.len().saturating_sub(base);
            let take = n.min(avail);
            stack.take_slots(stack.slots.len() - take)
        };
        self.sub_cstack_slots(drained.len());
        let values: Vec<Value> = drained.iter().map(|slot| slot.value).collect();
        self.unroot_slots(drained);
        values
    }

    /// Gets the `Value` at stack index or pseudo-index `idx` on thread `tid`.
    pub(crate) fn get_index(&self, tid: ThreadId, idx: c_int) -> Option<Value> {
        if idx == LUA_REGISTRYINDEX {
            return Some(Value::Table(self.registry));
        }
        if idx == LUA_GLOBALSINDEX {
            return Some(Value::Table(self.globals_of(tid)));
        }
        if idx == LUA_ENVIRONINDEX {
            let func = {
                let stacks = self.stacks.borrow();
                stacks.get(&tid).and_then(|s| s.frames.last()?.func)
            };
            let env = match func {
                Some(fid) => self.c_closure_env(fid),
                None => self.globals_of(tid),
            };
            return Some(Value::Table(env));
        }
        if idx < LUA_GLOBALSINDEX {
            // Upvalue index: 1-based `i = LUA_GLOBALSINDEX - idx` (overflow-free for all `c_int`).
            // Our C closures store `env` at internal upvalue 0 and C upvalues at `1..=nup`.
            let i = LUA_GLOBALSINDEX.abs_diff(idx) as usize;
            let func = {
                let stacks = self.stacks.borrow();
                stacks.get(&tid).and_then(|s| s.frames.last()?.func)
            }?;
            return self.with_vm_ref(|vm| vm.get_upvalue(Value::Function(func), i).map(|(_, v)| v));
        }
        let stacks = self.stacks.borrow();
        let stack = stacks.get(&tid)?;
        let pos = stack.resolve_slot(idx)?;
        Some(stack.slots[pos].value)
    }

    /// The globals of thread `tid`: a coroutine may have been given its own.
    pub(crate) fn globals_of(&self, tid: ThreadId) -> TableId {
        self.with_vm_ref(|vm| {
            vm.get_fenv(Value::Thread(tid))
                .unwrap_or_else(|| vm.globals())
        })
    }

    /// Replaces the globals of thread `tid` alone.
    pub(crate) fn set_globals_of(&self, tid: ThreadId, globals: TableId) -> Result<(), LuaError> {
        self.with_vm_host(|vm| {
            if tid == self.main_thread {
                vm.set_globals(globals)
            } else {
                vm.set_fenv(Value::Thread(tid), globals).map(|_| ())
            }
        })
    }

    /// Reads the environment table of a C closure (`upvalues[0]`, falling back to `vm.globals()`).
    pub(crate) fn c_closure_env(&self, fid: FuncId) -> TableId {
        self.with_vm_ref(|vm| match vm.get_upvalue(Value::Function(fid), 0) {
            Some((_, Value::Table(t))) => t,
            _ => vm.globals(),
        })
    }

    /// Returns whether `fid` is a C closure registered via `lua_pushcclosure`.
    pub(crate) fn is_c_closure(&self, fid: FuncId) -> bool {
        self.c_funcs.borrow().contains_key(&fid)
    }

    /// The `*mut lua_State` wrapper for `tid`, if it has one yet.
    fn known_thread_state(&self, tid: ThreadId) -> Option<*mut lua_State> {
        if tid == self.main_thread {
            return Some(self.main_state.get());
        }
        let states = self.thread_states.borrow();
        states.get(&tid).map(OwnedStatePtr::as_ptr)
    }

    /// Returns (or lazily allocates) the stable `*mut lua_State` wrapper for `tid`, lazily pruning those of collected
    /// coroutines.
    pub(crate) fn thread_state_ptr(&self, tid: ThreadId) -> *mut lua_State {
        if let Some(known) = self.known_thread_state(tid) {
            return known;
        }
        let owned = OwnedStatePtr::new(lua_State {
            shared: core::ptr::from_ref(self),
            thread: Some(tid),
            is_main: false,
        });
        let ptr = owned.as_ptr();
        self.stacks
            .borrow_mut()
            .entry(tid)
            .or_insert_with(ThreadCStack::new);
        let need_prune = {
            let mut map = self.thread_states.borrow_mut();
            map.insert(tid, owned);
            map.len() >= self.thread_states_prune_at.get()
        };
        if need_prune {
            let _in_use = self.in_use(tid);
            self.prune_dead_threads();
        }
        ptr
    }

    /// Interns (or creates) a `LightUserdata` value for raw pointer address `addr`.
    pub(crate) fn intern_light_userdata(&self, addr: usize) -> Result<Value, LuaError> {
        if let Some(&existing) = self.light_ud.borrow().get(&addr) {
            let live = self.with_vm_ref(|vm| {
                vm.userdata_ref::<LightUserdata>(existing)
                    .is_some_and(|ud| ud.0 == addr)
            });
            if live {
                return Ok(existing);
            }
        }
        let val = self.with_vm_host(|vm| vm.userdata(LightUserdata(addr), None, 0))?;
        let need_prune = {
            let mut map = self.light_ud.borrow_mut();
            map.insert(addr, val);
            map.len() >= self.light_ud_prune_at.get()
        };
        if need_prune {
            self.prune_light_userdata();
        }
        Ok(val)
    }

    fn prune_light_userdata(&self) {
        if self.with_vm_ref(Vm::is_retired) {
            return;
        }
        let mut map = self.light_ud.borrow_mut();
        self.with_vm_ref(|vm| {
            map.retain(|&addr, &mut v| {
                vm.userdata_ref::<LightUserdata>(v)
                    .is_some_and(|ud| ud.0 == addr)
            });
        });
        let next = map.len().saturating_mul(2).max(256);
        self.light_ud_prune_at.set(next);
    }

    /// Records a newly created C closure in `c_funcs`, lazily pruning collected closures.
    pub(crate) fn register_c_func(&self, fid: FuncId, func: lua_CFunction) {
        let need_prune = {
            let mut map = self.c_funcs.borrow_mut();
            map.insert(fid, func);
            map.len() >= self.c_funcs_prune_at.get()
        };
        if need_prune && !self.with_vm_ref(Vm::is_retired) {
            let mut map = self.c_funcs.borrow_mut();
            self.with_vm_ref(|vm| {
                map.retain(|&id, _| vm.is_function_live(id));
            });
            let next = map.len().saturating_mul(2).max(256);
            self.c_funcs_prune_at.set(next);
        }
    }

    /// Prunes `str_cstrs` entries whose `StrId` has been collected by GC (never freeing live strings).
    pub(crate) fn prune_str_cstrs(&self) {
        if self.with_vm_ref(Vm::is_retired) {
            return;
        }
        let mut map = self.str_cstrs.borrow_mut();
        let mut freed = 0usize;
        self.with_vm_ref(|vm| {
            map.retain(|&sid, entry| {
                if vm.bytes(Value::String(sid)).is_some() {
                    true
                } else {
                    freed = freed.saturating_add(entry.alloc_bytes());
                    false
                }
            });
        });
        let cur_len = map.len();
        drop(map);
        self.sub_cstr_bytes(freed);
        let new_bytes = self.str_cstrs_bytes.get().saturating_sub(freed);
        self.str_cstrs_bytes.set(new_bytes);
        self.str_cstrs_prune_at
            .set(cur_len.saturating_mul(2).max(256));
        self.str_cstrs_bytes_prune_at
            .set(new_bytes.saturating_mul(2).max(64 * 1024));
    }

    /// Prunes the states of collected coroutines that nothing is at work on (see [`InUse`]).
    fn prune_dead_threads(&self) {
        if self.with_vm_ref(Vm::is_retired) {
            return;
        }
        let mut removed_slots = Vec::new();
        let mut freed_cstr_bytes = 0usize;
        let mut states = self.thread_states.borrow_mut();
        let mut stacks = self.stacks.borrow_mut();
        let at_work = self.at_work.borrow();
        self.with_vm_ref(|vm| {
            states.retain(|tid, _| {
                let in_c_function = || stacks.get(tid).is_some_and(|st| st.frames.len() > 1);
                if vm.is_thread_live(*tid) || at_work.contains(tid) || in_c_function() {
                    return true;
                }
                if let Some(st) = stacks.remove(tid) {
                    for frame in &st.frames {
                        freed_cstr_bytes = freed_cstr_bytes.saturating_add(frame.temp_cstrs_bytes);
                    }
                    removed_slots.extend(st.slots);
                }
                false
            });
        });
        self.thread_states_prune_at
            .set(states.len().saturating_mul(2).max(64));
        drop((states, stacks, at_work));
        self.sub_cstack_slots(removed_slots.len());
        self.sub_cstr_bytes(freed_cstr_bytes);
        self.unroot_slots(removed_slots);
    }

    /// Returns the `LUA_T*` type tag for `value`.
    pub(crate) fn value_type_tag(&self, value: Value) -> c_int {
        match value {
            Value::Nil => LUA_TNIL,
            Value::Boolean(_) => LUA_TBOOLEAN,
            Value::Number(_) => LUA_TNUMBER,
            Value::String(_) => LUA_TSTRING,
            Value::Table(_) => LUA_TTABLE,
            Value::Function(_) => LUA_TFUNCTION,
            Value::Userdata(_) => {
                let is_light =
                    self.with_vm_ref(|vm| vm.userdata_ref::<LightUserdata>(value).is_some());
                if is_light {
                    LUA_TLIGHTUSERDATA
                } else {
                    LUA_TUSERDATA
                }
            }
            Value::Thread(_) => LUA_TTHREAD,
        }
    }

    /// Converts slot at `idx` to a NUL-terminated C string (converting numbers to strings in-place per Lua 5.1!).
    /// Returns `(ptr, byte_len)` where `ptr` stays valid as long as the Lua string remains alive in the VM
    /// (even across stack pops/removes/reorders, matching Lua 5.1's `TString` GC lifetime).
    pub(crate) fn tolstring(
        &self,
        tid: ThreadId,
        idx: c_int,
    ) -> Result<Option<(*const c_char, usize)>, LuaError> {
        let Some(val) = self.get_index(tid, idx) else {
            return Ok(None);
        };
        let slot_pos = {
            let stacks = self.stacks.borrow();
            stacks.get(&tid).and_then(|s| s.resolve_slot(idx))
        };

        // Fast path: pre-interned limit/diagnostic strings (zero allocation, works at 0 headroom)
        // or already-cached live `Value::String(sid)` in `str_cstrs`.
        if let Value::String(sid) = val {
            if let Some(res) = self.limit_strs.lookup_cstr(sid) {
                return Ok(Some(res));
            }
            if let Some(entry) = self.str_cstrs.borrow().get(&sid) {
                return Ok(Some((entry.as_c_ptr(), entry.byte_len())));
            }
        }

        // Obtain string `StrId` and bytes (coercing number -> Lua string in-place for stack slots
        // and C closure upvalues, matching Lua 5.1's `lua_tolstring`).
        let (sid, raw_bytes): (StrId, Vec<u8>) = match val {
            Value::String(sid) => {
                let Some(bytes) = self.with_vm_ref(|vm| vm.bytes(val).map(<[u8]>::to_vec)) else {
                    return Ok(None);
                };
                (sid, bytes)
            }
            Value::Number(n) => {
                let bytes = luagee::number::format(n).into_bytes();
                let new_str = if let Some(pos) = slot_pos {
                    let new_str = self.with_vm_alloc(|vm| vm.new_string(&bytes))?;
                    let old_root = {
                        let stacks = self.stacks.borrow();
                        stacks.get(&tid).and_then(|s| s.slots[pos].root)
                    };
                    let new_root = match old_root {
                        Some(id) => {
                            self.with_vm_host(|vm| vm.set_root(id, new_str))?;
                            Some(id)
                        }
                        None => self.root_value(new_str)?,
                    };
                    {
                        let mut stacks = self.stacks.borrow_mut();
                        if let Some(st) = stacks.get_mut(&tid) {
                            st.slots[pos].value = new_str;
                            st.slots[pos].root = new_root;
                        }
                    }
                    new_str
                } else if idx < LUA_GLOBALSINDEX {
                    let up_idx = LUA_GLOBALSINDEX.abs_diff(idx) as usize;
                    let Some(fid) = self
                        .stacks
                        .borrow()
                        .get(&tid)
                        .and_then(|s| s.frames.last()?.func)
                    else {
                        return Ok(None);
                    };
                    let new_str = self.with_vm_alloc(|vm| vm.new_string(&bytes))?;
                    let updated = self
                        .with_vm_host(|vm| vm.set_upvalue(Value::Function(fid), up_idx, new_str))?;
                    if updated.is_none() {
                        return Ok(None);
                    }
                    new_str
                } else {
                    return Ok(None);
                };
                let Value::String(sid) = new_str else {
                    return Ok(None);
                };
                (sid, bytes)
            }
            _ => return Ok(None),
        };

        // Re-check caches after potential number -> string interning (might match an already-cached string!).
        if let Some(res) = self.limit_strs.lookup_cstr(sid) {
            return Ok(Some(res));
        }
        if let Some(entry) = self.str_cstrs.borrow().get(&sid) {
            return Ok(Some((entry.as_c_ptr(), entry.byte_len())));
        }

        let alloc_bytes = raw_bytes.len().saturating_add(1);
        // `sid` is rooted on the stack/upvalue/Lua heap, so GC + pruning dead entries is safe.
        self.check_capi_memory(tid, alloc_bytes)?;

        let owned = OwnedCStr::from_bytes(&raw_bytes);
        let ptr = owned.as_c_ptr();
        let len = owned.byte_len();
        let need_prune = {
            let mut map = self.str_cstrs.borrow_mut();
            map.insert(sid, owned);
            let new_bytes = self.str_cstrs_bytes.get().saturating_add(alloc_bytes);
            self.str_cstrs_bytes.set(new_bytes);
            self.add_cstr_bytes(alloc_bytes);
            map.len() >= self.str_cstrs_prune_at.get()
                || new_bytes >= self.str_cstrs_bytes_prune_at.get()
        };
        if need_prune {
            self.prune_str_cstrs();
        }
        Ok(Some((ptr, len)))
    }

    /// Stores a deduplicated NUL-terminated string in the current C frame's temporary cache and returns its pointer.
    pub(crate) fn cache_frame_cstr(&self, tid: ThreadId, bytes: &[u8]) -> *const c_char {
        {
            let stacks = self.stacks.borrow();
            if let Some(existing) = stacks
                .get(&tid)
                .and_then(|st| st.frames.last())
                .and_then(|f| f.temp_cstrs.get(bytes))
            {
                return existing.as_c_ptr();
            }
        }
        let added = bytes.len().saturating_add(1);
        if !self.has_room(tid, added) {
            return c"".as_ptr();
        }
        let owned = OwnedCStr::from_bytes(bytes);
        let ptr = owned.as_c_ptr();
        let mut stacks = self.stacks.borrow_mut();
        let st = stacks.entry(tid).or_insert_with(ThreadCStack::new);
        if let Some(frame) = st.frames.last_mut() {
            frame.temp_cstrs.insert(owned);
            frame.temp_cstrs_bytes = frame.temp_cstrs_bytes.saturating_add(added);
            drop(stacks);
            self.add_cstr_bytes(added);
        }
        ptr
    }

    /// Stores a deduplicated NUL-terminated debug string for the lifetime of the state (for `lua_getinfo` `ar->source`).
    pub(crate) fn cache_debug_cstr(&self, tid: ThreadId, bytes: &[u8]) -> *const c_char {
        {
            let set = self.debug_cstrs.borrow();
            if let Some(existing) = set.get(bytes) {
                return existing.as_c_ptr();
            }
        }
        let added = bytes.len().saturating_add(1);
        if !self.has_room(tid, added) {
            return c"".as_ptr();
        }
        let owned = OwnedCStr::from_bytes(bytes);
        let ptr = owned.as_c_ptr();
        self.debug_cstrs.borrow_mut().insert(owned);
        self.add_cstr_bytes(added);
        ptr
    }

    /// Current fuel spent in this tick (including any in-progress top-level call).
    pub(crate) fn fuel_used(&self) -> u64 {
        let (limits, tick_left, call_left) =
            self.with_vm_ref(|vm| (vm.limits(), vm.tick_fuel_left(), vm.fuel_left()));
        let tick_spent = limits.fuel_per_tick.saturating_sub(tick_left);
        let active_spent = match self.active_call_budget.get() {
            Some(budget) => budget.saturating_sub(call_left),
            None => 0,
        };
        tick_spent.saturating_add(active_spent)
    }

    /// Creates a `HostFn` trampoline wrapping `c_fn` for `lua_pushcclosure`.
    pub(crate) fn make_c_trampoline(&self, c_fn: lua_CFunction) -> Arc<luagee::HostFn> {
        let shared_addr = core::ptr::from_ref(self) as usize;
        Arc::new(move |vm: &mut Vm, args: Args| {
            // SAFETY:
            // 1. Lifetime: `SharedState` owns `Box<Lua>` and drops `Lua` (destroying every `HostFn` closure stored
            //    inside it) BEFORE freeing `SharedState`, so `shared_addr` always points to the live `SharedState`.
            // 2. Single-threaded access: This `Arc<HostFn>` is stored exclusively inside this `SharedState`'s
            //    private `Box<Lua>` (never shared outside `luagee_capi`), `luagee` never spawns threads and invokes
            //    callbacks strictly synchronously on the caller's thread, and `lua_State*` is single-threaded per
            //    the Lua 5.1 C-API contract.
            let shared = unsafe { &*(shared_addr as *const SharedState) };

            let tid = vm.current_thread();
            let func_id = vm.active_function(args);
            if shared.in_c_call_depth.get() >= MAX_C_CALL_DEPTH {
                return Err(vm.error("C stack overflow"));
            }

            // Prepare argument values and allocate roots before entering C; clean up partial roots on OOM.
            let argc = args.len();
            if argc > 0 {
                let cur_len = shared
                    .stacks
                    .borrow()
                    .get(&tid)
                    .map_or(0, |s| s.slots.len());
                if cur_len
                    .checked_add(argc)
                    .is_none_or(|total| total > LUAI_MAXSTACK)
                {
                    return Err(vm.error("stack overflow"));
                }
            }
            let arg_bytes = argc.saturating_mul(core::mem::size_of::<StackSlot>());
            let thread_L = match shared.known_thread_state(tid) {
                Some(known) if argc == 0 || arg_bytes <= shared.headroom_beside(vm) => known,
                known => {
                    let state_bytes = if known.is_some() { 0 } else { THREAD_BYTES };
                    let _callback = CallbackGuard::enter(shared, vm);
                    // The arguments and the coroutine are the running call's, so a collection leaves them.
                    shared.check_capi_memory(tid, arg_bytes.saturating_add(state_bytes))?;
                    shared.thread_state_ptr(tid)
                }
            };
            let mut arg_slots: Vec<StackSlot> = Vec::with_capacity(argc);
            for i in 0..argc {
                let v = vm.arg(args, i);
                let root = if is_gc_value(v) {
                    match vm.alloc_root(v) {
                        Ok(id) => Some(id),
                        Err(err) => {
                            Self::free_slot_roots(vm, arg_slots);
                            return Err(err);
                        }
                    }
                } else {
                    None
                };
                arg_slots.push(StackSlot { value: v, root });
            }

            {
                let mut stacks = shared.stacks.borrow_mut();
                let st = stacks.entry(tid).or_insert_with(ThreadCStack::new);
                st.frames.push(CFrame::new(st.slots.len(), func_id, true));
                st.slots.extend(arg_slots);
            }
            shared.add_cstack_slots(argc);

            let guard = CallbackGuard::enter(shared, vm);
            let c_call_guard = CCallGuard::enter(shared);

            // Call the C function inside `catch_unwind` so `lua_error` unwinds stop strictly here
            // and NEVER cross `luagee`'s `UnwindScope`.
            let call_res = std::panic::catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: `c_fn` is a user-supplied C callback invoked with a valid `lua_State *` whose
                // `active_vm` is bound to `vm` and whose C-stack frame holds the function's arguments.
                unsafe { c_fn(thread_L) }
            }));

            drop(c_call_guard);
            drop(guard);

            match call_res {
                Ok(nret) => {
                    let (frame, drained_slots) = shared
                        .stacks
                        .borrow_mut()
                        .get_mut(&tid)
                        .expect("thread C-stack exists for active frame")
                        .pop_frame();
                    shared.sub_cstack_slots(drained_slots.len());
                    shared.sub_cstr_bytes(frame.temp_cstrs_bytes);

                    let want = if frame.yielded {
                        frame.yield_nresults
                    } else if nret > 0 {
                        nret as usize
                    } else {
                        0
                    };
                    let start = drained_slots.len().saturating_sub(want);
                    let results: Vec<Value> =
                        drained_slots[start..].iter().map(|s| s.value).collect();

                    // Push results to `vm` BEFORE freeing root slots so results stay GC-rooted continuously.
                    let vm_res = if frame.yielded {
                        vm.yield_results(&results)
                    } else {
                        vm.results(&results)
                    };
                    Self::free_slot_roots(vm, drained_slots);
                    vm_res
                }
                Err(payload) => {
                    let raise_info = payload
                        .downcast_ref::<LuaRaise>()
                        .map(|r| (r.located, r.tid));
                    let (err_val, drained_slots, freed_cstr_bytes) = {
                        let mut stacks = shared.stacks.borrow_mut();
                        let st = stacks
                            .get_mut(&tid)
                            .expect("thread C-stack exists for active frame");
                        let (frame, mut drained) = st.pop_frame();
                        let top_val = drained.last().map_or(Value::Nil, |s| s.value);
                        let err_val = match raise_info {
                            Some((_, err_tid)) if err_tid != tid => {
                                let raised = stacks.get_mut(&err_tid).and_then(|st| st.pop_slot());
                                let value = raised.as_ref().map_or(top_val, |slot| slot.value);
                                drained.extend(raised);
                                value
                            }
                            _ => top_val,
                        };
                        (err_val, drained, frame.temp_cstrs_bytes)
                    };
                    shared.sub_cstack_slots(drained_slots.len());
                    shared.sub_cstr_bytes(freed_cstr_bytes);

                    // Free root slots (never triggers GC, so `err_val` remains valid until `call_native` takes it).
                    Self::free_slot_roots(vm, drained_slots);

                    if let Some((located, _)) = raise_info {
                        Err(LuaError::runtime(
                            err_val,
                            luagee::Traceback::default(),
                            located,
                        ))
                    } else if let Some(limit) = payload.downcast_ref::<LuaLimitRaise>() {
                        Err(LuaError::Limit(limit.0))
                    } else {
                        Err(vm.error("unexpected panic inside C callback"))
                    }
                }
            }
        })
    }
}

/// Raises the error object currently on top of `L`'s stack. Never returns.
///
/// Inside a protected boundary (`lua_CFunction` or `lua_cpcall`), unwinds via `panic_any(LuaRaise)`.
/// At top level (unprotected), calls `atpanic` if set and aborts cleanly so no Rust panic crosses `extern "C"`.
pub(crate) fn raise_top_error(L: *mut lua_State, located: bool) -> ! {
    // SAFETY: Caller verified `L` is a live `lua_State`.
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        std::process::abort();
    };
    if shared.protected_depth.get() > 0 {
        std::panic::panic_any(LuaRaise {
            located,
            tid: thread_id_of(st, shared),
        });
    }
    unprotected_panic(L, st, shared)
}

/// Handles a `LuaError` returned by an internal `Vm` operation during a C-API call. Never returns.
pub(crate) fn raise_vm_error(L: *mut lua_State, err: LuaError) -> ! {
    // SAFETY: Caller verified `L` is a live `lua_State`.
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        std::process::abort();
    };
    let tid = thread_id_of(st, shared);
    match err {
        LuaError::Runtime(thrown) => {
            shared.push_error(tid, thrown.value, LUA_ERRRUN);
            raise_top_error(L, thrown.located)
        }
        LuaError::Limit(limit) => {
            if shared.protected_depth.get() > 0 {
                std::panic::panic_any(LuaLimitRaise(limit));
            }
            shared.push_limit_message(tid, limit);
            unprotected_panic(L, st, shared)
        }
        error => {
            shared.push_host_error(tid, &error.to_string(), LUA_ERRRUN);
            raise_top_error(L, false)
        }
    }
}

/// Ends the time in which an error is one of the panic handler's own: the handler may leave by unwinding.
struct InPanicGuard<'a> {
    shared: &'a SharedState,
}

impl Drop for InPanicGuard<'_> {
    fn drop(&mut self) {
        self.shared.in_panic.set(false);
    }
}

/// Handles an unprotected error outside any `lua_pcall`/`lua_cpcall`/`lua_CFunction`. Never returns.
fn unprotected_panic(L: *mut lua_State, st: &lua_State, shared: &SharedState) -> ! {
    if shared.in_panic.replace(true) {
        eprintln!("PANIC: recursive error in panic handler");
        std::process::abort();
    }
    let _in_panic_guard = InPanicGuard { shared };
    let _c_call_guard = CCallGuard::enter(shared);
    let tid = thread_id_of(st, shared);
    let _in_use = shared.in_use(tid);
    if let Some(panicf) = shared.panicf.get() {
        // SAFETY: User-registered panic handler invoked with valid `L` and error message on top of stack.
        let _ = unsafe { panicf(L) };
    }
    let msg = shared
        .tolstring(tid, -1)
        .ok()
        .flatten()
        .map(|(ptr, len)| {
            // SAFETY: `tolstring` returned a valid pointer to `len` bytes.
            let slice = unsafe { core::slice::from_raw_parts(ptr.cast::<u8>(), len) };
            String::from_utf8_lossy(slice).into_owned()
        })
        .unwrap_or_else(|| "(error object is not a string)".to_owned());
    eprintln!("PANIC: unprotected error in call to Lua API ({msg})");
    std::process::abort();
}

/// Converts a non-null C string pointer to `&[u8]`.
///
/// # Safety
/// `s` must be null or point to a valid NUL-terminated C string.
#[inline]
pub(crate) unsafe fn cstr_bytes<'a>(s: *const c_char) -> Option<&'a [u8]> {
    if s.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees non-null `s` points to a valid NUL-terminated C string.
    Some(unsafe { CStr::from_ptr(s) }.to_bytes())
}

/// Ensures `sz` extra slots can be pushed without exceeding `LUAI_MAXSTACK` or `Limits::memory`.
pub(crate) fn check_stack_capacity(st: &lua_State, shared: &SharedState, extra: c_int) -> bool {
    if extra < 0 {
        return false;
    }
    let tid = thread_id_of(st, shared);
    let extra = extra as usize;
    let cur = shared
        .stacks
        .borrow()
        .get(&tid)
        .map_or(0, |s| s.slots.len());
    if cur
        .checked_add(extra)
        .is_none_or(|total| total > LUAI_MAXSTACK)
    {
        return false;
    }
    let Some(extra_bytes) = extra.checked_mul(core::mem::size_of::<StackSlot>()) else {
        return false;
    };
    shared.has_room(tid, extra_bytes)
}

/// Maps `Limit` to Lua 5.1 status code (`LUA_ERRMEM` for memory limit, `LUA_ERRRUN` for fuel/other limits).
#[inline]
pub(crate) fn limit_to_status(limit: Limit) -> c_int {
    match limit {
        Limit::Memory => LUA_ERRMEM,
        _ => LUA_ERRRUN,
    }
}

/// Maps `ThreadStatusKind` + recorded status to `lua_status` return code.
pub(crate) fn compute_thread_status(st: &lua_State, shared: &SharedState) -> c_int {
    let tid = thread_id_of(st, shared);
    if tid == shared.main_thread {
        return LUA_OK;
    }
    let recorded = shared
        .stacks
        .borrow()
        .get(&tid)
        .map_or(LUA_OK, |s| s.status);
    match shared.with_vm_ref(|vm| vm.thread_status(tid)) {
        Some(luagee::ThreadStatusKind::Suspended) => LUA_YIELD,
        Some(
            luagee::ThreadStatusKind::Fresh
            | luagee::ThreadStatusKind::Running
            | luagee::ThreadStatusKind::Normal,
        ) => LUA_OK,
        Some(luagee::ThreadStatusKind::Dead) => {
            if recorded == LUA_YIELD {
                LUA_OK
            } else {
                recorded
            }
        }
        Some(luagee::ThreadStatusKind::Error) => {
            if recorded != LUA_OK && recorded != LUA_YIELD {
                recorded
            } else {
                LUA_ERRRUN
            }
        }
        _ => recorded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        LUA_GCCOLLECT, LUA_OK, LUA_TTABLE, lua_close, lua_gc, lua_getfield, lua_newthread,
        lua_next, lua_pcall, lua_settop, lua_tointeger, lua_type, luaL_loadstring, luaL_newstate,
        luaL_openlibs,
    };

    #[test]
    fn memory_limit_message_is_readable_when_the_stack_uses_all_headroom() {
        unsafe {
            let state = luaL_newstate();
            let (st, shared) = state_ref(state).unwrap();
            let tid = thread_id_of(st, shared);
            let slot_bytes = core::mem::size_of::<StackSlot>();
            let mut limits = shared.with_vm_ref(Vm::limits);
            let vm_memory = shared.with_vm_ref(Vm::memory);
            limits.memory = (Limits::MIN_MEMORY..Limits::MIN_MEMORY + slot_bytes)
                .find(|&cap| (cap + cap / 4 - vm_memory) % slot_bytes < 8)
                .unwrap();
            shared.with_vm_host(|vm| vm.set_limits(limits)).unwrap();
            lua_settop(state, LUAI_MAXSTACK as c_int);
            assert!(shared.capi_memory_headroom() < 8);
            shared.push_oom_string(tid);
            let rendered = shared.tolstring(tid, -1);
            let message = rendered
                .ok()
                .flatten()
                .map(|(ptr, _)| CStr::from_ptr(ptr).to_string_lossy().into_owned());
            shared.push_err_in_err(tid);
            let err_in_err = shared
                .tolstring(tid, -1)
                .ok()
                .flatten()
                .map(|(ptr, _)| CStr::from_ptr(ptr).to_string_lossy().into_owned());
            shared.push_limit_message(tid, Limit::FuelPerCall);
            let fuel_msg = shared
                .tolstring(tid, -1)
                .ok()
                .flatten()
                .map(|(ptr, _)| CStr::from_ptr(ptr).to_string_lossy().into_owned());
            lua_close(state);
            assert_eq!(message.as_deref(), Some("not enough memory"));
            assert_eq!(err_in_err.as_deref(), Some("error in error handling"));
            assert!(
                fuel_msg.as_deref().is_some_and(|s| s.contains("fuel")),
                "unexpected fuel limit message: {fuel_msg:?}"
            );
        }
    }

    #[test]
    fn live_coroutines_are_looked_through_again_only_when_twice_as_many() {
        unsafe {
            let state = luaL_newstate();
            let (_, shared) = state_ref(state).unwrap();
            let mut prune_at = Vec::new();
            for _ in 0..1000 {
                lua_newthread(state);
                if prune_at.last() != Some(&shared.thread_states_prune_at.get()) {
                    prune_at.push(shared.thread_states_prune_at.get());
                }
            }
            let states = shared.thread_states.borrow().len();

            lua_settop(state, 0);
            lua_gc(state, LUA_GCCOLLECT, 0);
            shared.prune_dead_threads();
            let after = (
                shared.thread_states.borrow().len(),
                shared.stacks.borrow().len(),
                shared.thread_states_prune_at.get(),
            );
            lua_close(state);
            assert_eq!(states, 1000);
            assert_eq!(prune_at, [64, 128, 256, 512, 1024]);
            assert_eq!(after, (0, 1, 64));
        }
    }

    #[test]
    fn lua_next_roots_weak_value_before_gc_capable_memory_check() {
        unsafe {
            let state = luaL_newstate();
            luaL_openlibs(state);
            // Create a weak-value table whose sole value is an otherwise unreachable table,
            // plus reclaimable garbage so a GC triggered during `lua_next` frees headroom
            // and would sweep the weak value if it were not already rooted before GC!
            let code = c"
                local t = setmetatable({}, { __mode = 'v' })
                t.k = { tag = 42 }
                do
                    local junk = {}
                    for i = 1, 200 do junk[i] = string.rep('x', 128) .. i end
                end
                return t
            ";
            assert_eq!(luaL_loadstring(state, code.as_ptr()), LUA_OK);
            assert_eq!(lua_pcall(state, 0, 1, 0), LUA_OK);
            let (_, shared) = state_ref(state).unwrap();
            let slot_bytes = core::mem::size_of::<StackSlot>();
            let mut limits = shared.with_vm_ref(Vm::limits);
            let vm_memory = shared.with_vm_ref(Vm::memory);
            limits.memory = vm_memory.max(Limits::MIN_MEMORY) + 4096;
            shared.with_vm_host(|vm| vm.set_limits(limits)).unwrap();
            // Fill the stack with `nil` slots (leaving weak table at index 1 and `nil` at top)
            // so headroom drops below 1 `StackSlot`.
            let filler = (shared.capi_memory_headroom() / slot_bytes) as c_int;
            assert!(filler >= 4);
            lua_settop(state, 1 + filler);
            // Lower `limits.memory` by a few slots so that even AFTER `lua_next` pops the top `nil`,
            // pushing `(k, v)` still sees 0 headroom and runs `gc_collect_without_finalizers()`!
            let used = shared.with_vm_ref(Vm::memory) + shared.cstack_slots.get() * slot_bytes;
            limits.memory = (used * 4 / 5)
                .saturating_sub(slot_bytes * 4)
                .max(Limits::MIN_MEMORY);
            shared.with_vm_host(|vm| vm.set_limits(limits)).unwrap();
            assert_eq!(shared.capi_memory_headroom(), 0);

            // Call `lua_next` under a protected guard so any stale-value error unwinds cleanly.
            let _guard = ProtectedGuard::enter(shared);
            let res = std::panic::catch_unwind(AssertUnwindSafe(|| lua_next(state, 1)));
            drop(_guard);
            let (ok_type, tag) = match res {
                Ok(1) => {
                    let tp = lua_type(state, -1);
                    lua_getfield(state, -1, c"tag".as_ptr());
                    let tag = lua_tointeger(state, -1);
                    (Some(tp), tag)
                }
                _ => (None, 0),
            };
            lua_close(state);
            assert_eq!(ok_type, Some(LUA_TTABLE));
            assert_eq!(tag, 42);
        }
    }
}
