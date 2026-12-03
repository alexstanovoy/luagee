//! Core Lua 5.1 C-API functions (`lua_*`).

use core::ffi::{c_char, c_int, c_void};
use core::panic::AssertUnwindSafe;

use luagee::{Limit, LuaError, PcallOutcome, ResumeOutcome, ThreadStatusKind, Value, Vm};

use crate::state::{
    CCallGuard, CFrame, DEFAULT_KEYS, FullUserdata, LightUserdata, LuaLimitRaise, LuaRaise,
    MAX_C_CALL_DEPTH, MAX_C_UPVALUES, ProtectedGuard, StackSlot, ThreadCStack,
    check_stack_capacity, close_state, compute_thread_status, create_state, cstr_bytes,
    default_limits, limit_to_status, raise_top_error, raise_vm_error, state_ref, thread_id_of,
};
use crate::types::{
    LUA_ENVIRONINDEX, LUA_ERRERR, LUA_ERRMEM, LUA_ERRRUN, LUA_ERRSYNTAX, LUA_GCCOLLECT,
    LUA_GCCOUNT, LUA_GCCOUNTB, LUA_GCRESTART, LUA_GCSETPAUSE, LUA_GCSETSTEPMUL, LUA_GCSTEP,
    LUA_GCSTOP, LUA_GLOBALSINDEX, LUA_IDSIZE, LUA_MULTRET, LUA_OK, LUA_REGISTRYINDEX, LUA_TBOOLEAN,
    LUA_TFUNCTION, LUA_TLIGHTUSERDATA, LUA_TNIL, LUA_TNONE, LUA_TNUMBER, LUA_TSTRING, LUA_TTABLE,
    LUA_TTHREAD, LUA_TUSERDATA, LUA_YIELD, LUAI_MAXSTACK, lua_Alloc, lua_CFunction, lua_Debug,
    lua_Integer, lua_Number, lua_Reader,
};

pub use crate::state::lua_State;

// ---------------------------------------------------------------------------
// State manipulation
// ---------------------------------------------------------------------------

/// Creates a new Lua state with [`luagee::Limits::DEFAULT`] and [`luagee::MathMode::Deterministic`],
/// recording `(f, ud)` for [`lua_getallocf`] while keeping heap accounting under `luagee`'s memory cap.
///
/// # Safety
///
/// The returned `lua_State *`, if non-null, must eventually be destroyed once with [`lua_close`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_newstate(f: Option<lua_Alloc>, ud: *mut c_void) -> *mut lua_State {
    create_state(default_limits(), DEFAULT_KEYS, f, ud)
}

/// Runs remaining userdata `__gc` finalizers in reverse creation order and destroys the main Lua state `L`.
///
/// # Safety
///
/// `L` must be null or a live main `lua_State` created by [`lua_newstate`], [`crate::luaL_newstate`], or
/// [`crate::luagee_newstate_with_limits`], and must not be used after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_close(L: *mut lua_State) {
    // SAFETY: Caller passes null or a live main `lua_State` to destroy.
    unsafe { close_state(L) };
}

/// Creates a new coroutine thread, pushes it onto `L`'s stack, and returns its `lua_State` pointer.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on memory/limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_newthread(L: *mut lua_State) -> *mut lua_State {
    // SAFETY: Caller passes a valid `lua_State *` (or null, handled safely).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return core::ptr::null_mut();
    };
    let tid = thread_id_of(st, shared);
    shared.prune_dead_threads(tid);
    let new_tid = match shared.with_vm_alloc(Vm::new_empty_thread) {
        Ok(id) => id,
        Err(err) => raise_vm_error(L, err),
    };
    if let Err(err) = shared.push_value(tid, Value::Thread(new_tid)) {
        raise_vm_error(L, err);
    }
    shared.thread_state_ptr(new_tid)
}

/// Sets a new panic function invoked on unprotected errors and returns the previous one.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_atpanic(
    L: *mut lua_State,
    panicf: Option<lua_CFunction>,
) -> Option<lua_CFunction> {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let (_, shared) = (unsafe { state_ref(L) })?;
    shared.panicf.replace(panicf)
}

// ---------------------------------------------------------------------------
// Basic stack manipulation
// ---------------------------------------------------------------------------

/// Returns the index of the top element in `L`'s stack (`0` for an empty stack).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_gettop(L: *mut lua_State) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let stacks = shared.stacks.borrow();
    stacks.get(&tid).map_or(0, |s| s.top() as c_int)
}

/// Sets the stack top to `idx`, filling new slots with `nil` or discarding excess slots.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_settop(L: *mut lua_State, idx: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let max_add_by_mem = shared.capi_memory_headroom() / core::mem::size_of::<StackSlot>();
    let (drained, added): (Vec<StackSlot>, usize) = {
        let mut stacks = shared.stacks.borrow_mut();
        let stack = stacks.entry(tid).or_insert_with(ThreadCStack::new);
        let base = stack.base();
        let top = stack.top();
        let new_top = if idx >= 0 {
            idx as usize
        } else {
            let pop = idx.unsigned_abs() as usize;
            top.saturating_add(1).saturating_sub(pop)
        };
        let cur_len = stack.slots.len();
        let desired_len = base.saturating_add(new_top).min(LUAI_MAXSTACK.max(cur_len));
        if desired_len < cur_len {
            (stack.slots.drain(desired_len..).collect(), 0)
        } else {
            let grow = desired_len.saturating_sub(cur_len).min(max_add_by_mem);
            let target_len = cur_len.saturating_add(grow);
            while stack.slots.len() < target_len {
                stack.slots.push(StackSlot::primitive(Value::Nil));
            }
            (Vec::new(), grow)
        }
    };
    if added > 0 {
        shared.add_cstack_slots(added);
    }
    if !drained.is_empty() {
        shared.sub_cstack_slots(drained.len());
        shared.unroot_slots(drained);
    }
}

/// Pushes a copy of the element at `idx` onto the stack.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on memory/limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_pushvalue(L: *mut lua_State, idx: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let val = shared.get_index(tid, idx).unwrap_or(Value::Nil);
    if let Err(err) = shared.push_value(tid, val) {
        raise_vm_error(L, err);
    }
}

/// Removes the element at valid stack index `idx`, shifting elements above it down.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_remove(L: *mut lua_State, idx: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let removed = {
        let mut stacks = shared.stacks.borrow_mut();
        let Some(stack) = stacks.get_mut(&tid) else {
            return;
        };
        let Some(pos) = stack.resolve_slot(idx) else {
            return;
        };
        Some(stack.slots.remove(pos))
    };
    if let Some(slot) = removed {
        shared.sub_cstack_slots(1);
        shared.unroot_slot(slot.root);
    }
}

/// Moves the top element into valid stack index `idx`, shifting elements above it up.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_insert(L: *mut lua_State, idx: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let mut stacks = shared.stacks.borrow_mut();
    let Some(stack) = stacks.get_mut(&tid) else {
        return;
    };
    let Some(pos) = stack.resolve_slot(idx) else {
        return;
    };
    if stack.slots.len() > stack.base() {
        let top_slot = stack.slots.pop().expect("non-empty frame");
        let insert_at = pos.min(stack.slots.len());
        stack.slots.insert(insert_at, top_slot);
    }
}

/// Moves the top element into `idx` (supporting pseudo-indices) and pops it from the stack.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_replace(L: *mut lua_State, idx: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);

    if idx == LUA_GLOBALSINDEX {
        let Some(val) = shared.get_index(tid, -1) else {
            return;
        };
        let res = if let Value::Table(tbl) = val {
            shared.with_vm_host(|vm| vm.set_globals(tbl))
        } else {
            Ok(())
        };
        let _ = shared.pop_value(tid);
        if let Err(err) = res {
            raise_vm_error(L, err);
        }
        return;
    }

    if idx == LUA_ENVIRONINDEX {
        let Some(val) = shared.get_index(tid, -1) else {
            return;
        };
        let res = if let Value::Table(tbl) = val {
            let func = {
                let stacks = shared.stacks.borrow();
                stacks.get(&tid).and_then(|s| s.frames.last()?.func)
            };
            match func {
                Some(fid) => shared
                    .with_vm_host(|vm| vm.set_upvalue(Value::Function(fid), 0, val).map(|_| ())),
                None => shared.with_vm_host(|vm| vm.set_globals(tbl)),
            }
        } else {
            Ok(())
        };
        let _ = shared.pop_value(tid);
        if let Err(err) = res {
            raise_vm_error(L, err);
        }
        return;
    }

    if idx < LUA_GLOBALSINDEX {
        let up_idx = LUA_GLOBALSINDEX.abs_diff(idx) as usize;
        let Some(val) = shared.get_index(tid, -1) else {
            return;
        };
        let func = {
            let stacks = shared.stacks.borrow();
            stacks.get(&tid).and_then(|s| s.frames.last()?.func)
        };
        let res = if let Some(fid) = func {
            shared
                .with_vm_host(|vm| vm.set_upvalue(Value::Function(fid), up_idx, val))
                .map(|_| ())
        } else {
            Ok(())
        };
        let _ = shared.pop_value(tid);
        if let Err(err) = res {
            raise_vm_error(L, err);
        }
        return;
    }

    if idx == LUA_REGISTRYINDEX {
        // Registry cannot be replaced; discard top value safely.
        let _ = shared.pop_value(tid);
        return;
    }

    // Normal stack slot replacement.
    let replaced_old = {
        let mut stacks = shared.stacks.borrow_mut();
        let Some(stack) = stacks.get_mut(&tid) else {
            return;
        };
        let Some(pos) = stack.resolve_slot(idx) else {
            return;
        };
        if stack.slots.len() <= stack.base() {
            return;
        }
        let top_slot = stack.slots.pop().expect("non-empty frame");
        if pos < stack.slots.len() {
            Some(core::mem::replace(&mut stack.slots[pos], top_slot))
        } else {
            // Replacing the top element with itself: keep it intact (re-push nothing; net effect is pop).
            Some(top_slot)
        }
    };
    if let Some(old) = replaced_old {
        shared.sub_cstack_slots(1);
        shared.unroot_slot(old.root);
    }
}

/// Ensures at least `sz` extra free stack slots are available, returning `1` on success or `0` if capped.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_checkstack(L: *mut lua_State, sz: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    c_int::from(check_stack_capacity(st, shared, sz))
}

/// Pops `n` values from thread `from` and pushes them onto thread `to` within the same interpreter state.
///
/// # Safety
///
/// `from` and `to` must be null or valid live `lua_State` pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_xmove(from: *mut lua_State, to: *mut lua_State, n: c_int) {
    if from.is_null() || to.is_null() || from == to || n <= 0 {
        return;
    }
    // SAFETY: Caller passes valid `lua_State *` pointers belonging to the same interpreter.
    let Some((st_from, shared_from)) = (unsafe { state_ref(from) }) else {
        return;
    };
    let Some((st_to, shared_to)) = (unsafe { state_ref(to) }) else {
        return;
    };
    if !core::ptr::eq(shared_from, shared_to) {
        return;
    }
    let tid_from = thread_id_of(st_from, shared_from);
    let tid_to = thread_id_of(st_to, shared_to);
    if tid_from == tid_to {
        return;
    }
    let count = n as usize;
    let mut stacks = shared_from.stacks.borrow_mut();
    let dst_len = stacks.get(&tid_to).map_or(0, |s| s.slots.len());
    let avail = stacks.get(&tid_from).map_or(0, ThreadCStack::top);
    let take = count.min(avail);
    if take == 0 || dst_len.saturating_add(take) > LUAI_MAXSTACK {
        return;
    }
    let moved: Vec<StackSlot> = {
        let Some(src) = stacks.get_mut(&tid_from) else {
            return;
        };
        let start = src.slots.len() - take;
        src.slots.drain(start..).collect()
    };
    let dst = stacks.entry(tid_to).or_insert_with(ThreadCStack::new);
    dst.slots.extend(moved);
}

// ---------------------------------------------------------------------------
// Access functions (stack -> C)
// ---------------------------------------------------------------------------

/// Returns the Lua type tag (`LUA_T*`) of the value at `idx`, or [`LUA_TNONE`] if invalid.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_type(L: *mut lua_State, idx: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return LUA_TNONE;
    };
    let tid = thread_id_of(st, shared);
    match shared.get_index(tid, idx) {
        Some(v) => shared.value_type_tag(v),
        None => LUA_TNONE,
    }
}

/// Returns a static NUL-terminated type name for Lua type tag `tp` (`"no value"` for invalid tags).
///
/// # Safety
///
/// `_L` is ignored and may be null or a valid `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_typename(_L: *mut lua_State, tp: c_int) -> *const c_char {
    let s: &'static [u8] = match tp {
        LUA_TNIL => b"nil\0",
        LUA_TBOOLEAN => b"boolean\0",
        LUA_TLIGHTUSERDATA | LUA_TUSERDATA => b"userdata\0",
        LUA_TNUMBER => b"number\0",
        LUA_TSTRING => b"string\0",
        LUA_TTABLE => b"table\0",
        LUA_TFUNCTION => b"function\0",
        LUA_TTHREAD => b"thread\0",
        _ => b"no value\0",
    };
    s.as_ptr().cast::<c_char>()
}

/// Returns `1` if the value at `idx` is a number or a string convertible to a number, `0` otherwise.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_isnumber(L: *mut lua_State, idx: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let Some(val) = shared.get_index(tid, idx) else {
        return 0;
    };
    let ok = match val {
        Value::Number(_) => true,
        Value::String(_) => {
            shared.with_vm_ref(|vm| vm.bytes(val).and_then(luagee::number::parse).is_some())
        }
        _ => false,
    };
    c_int::from(ok)
}

/// Returns `1` if the value at `idx` is a string or a number, `0` otherwise.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_isstring(L: *mut lua_State, idx: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    match shared.get_index(tid, idx) {
        Some(Value::String(_) | Value::Number(_)) => 1,
        _ => 0,
    }
}

/// Returns `1` if the value at `idx` is a native/C function, `0` otherwise.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_iscfunction(L: *mut lua_State, idx: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let Some(val) = shared.get_index(tid, idx) else {
        return 0;
    };
    c_int::from(shared.with_vm_ref(|vm| vm.is_native_function(val)))
}

/// Returns `1` if the value at `idx` is full or light userdata, `0` otherwise.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_isuserdata(L: *mut lua_State, idx: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    c_int::from(matches!(
        shared.get_index(tid, idx),
        Some(Value::Userdata(_))
    ))
}

/// Returns `1` if values at `idx1` and `idx2` are primitively equal without invoking `__eq`, `0` otherwise.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_rawequal(L: *mut lua_State, idx1: c_int, idx2: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let (Some(a), Some(b)) = (shared.get_index(tid, idx1), shared.get_index(tid, idx2)) else {
        return 0;
    };
    c_int::from(shared.with_vm_ref(|vm| vm.values_raw_equal(a, b)))
}

/// Returns `1` if values at `idx1` and `idx2` are equal under Lua `==` (calling `__eq`), `0` otherwise.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` if `__eq` errors.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_equal(L: *mut lua_State, idx1: c_int, idx2: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let (Some(a), Some(b)) = (shared.get_index(tid, idx1), shared.get_index(tid, idx2)) else {
        return 0;
    };
    match shared.with_vm_call(|vm| vm.values_equal(a, b)) {
        Ok(eq) => c_int::from(eq),
        Err(err) => raise_vm_error(L, err),
    }
}

/// Returns `1` if value at `idx1` is less than value at `idx2` under Lua `<` (calling `__lt`), `0` otherwise.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` if `__lt` errors.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_lessthan(L: *mut lua_State, idx1: c_int, idx2: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let (Some(a), Some(b)) = (shared.get_index(tid, idx1), shared.get_index(tid, idx2)) else {
        return 0;
    };
    match shared.with_vm_call(|vm| vm.values_less_than(a, b)) {
        Ok(lt) => c_int::from(lt),
        Err(err) => raise_vm_error(L, err),
    }
}

/// Converts the value at `idx` to a [`lua_Number`], returning `0.0` if it is not a number or numeric string.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_tonumber(L: *mut lua_State, idx: c_int) -> lua_Number {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0.0;
    };
    let tid = thread_id_of(st, shared);
    let Some(val) = shared.get_index(tid, idx) else {
        return 0.0;
    };
    match val {
        Value::Number(n) => n,
        Value::String(_) => shared
            .with_vm_ref(|vm| vm.bytes(val).and_then(luagee::number::parse))
            .unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Converts the value at `idx` to a [`lua_Integer`] (truncated toward zero), returning `0` if not numeric.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_tointeger(L: *mut lua_State, idx: c_int) -> lua_Integer {
    // SAFETY: Delegates directly to `lua_tonumber` with the same pointer `L`.
    let n = unsafe { lua_tonumber(L, idx) };
    luagee::number::truncate(n) as lua_Integer
}

/// Returns `1` if the value at `idx` is truthy (not `false` or `nil`), `0` otherwise.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_toboolean(L: *mut lua_State, idx: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    match shared.get_index(tid, idx) {
        Some(val) => c_int::from(val.is_truthy()),
        None => 0,
    }
}

/// Converts the value at `idx` to a NUL-terminated byte string (converting numbers in place), optionally storing
/// its byte length in `len`. Returns null if the value is neither a string nor a number.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `len` is non-null, it must be valid for writes of `usize`.
/// The returned pointer stays valid while the string remains rooted on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_tolstring(
    L: *mut lua_State,
    idx: c_int,
    len: *mut usize,
) -> *const c_char {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        if !len.is_null() {
            // SAFETY: Checked `len` is non-null.
            unsafe { *len = 0 };
        }
        return core::ptr::null();
    };
    let tid = thread_id_of(st, shared);
    match shared.tolstring(tid, idx) {
        Ok(Some((ptr, byte_len))) => {
            if !len.is_null() {
                // SAFETY: Checked `len` is non-null.
                unsafe { *len = byte_len };
            }
            ptr
        }
        Ok(None) => {
            if !len.is_null() {
                // SAFETY: Checked `len` is non-null.
                unsafe { *len = 0 };
            }
            core::ptr::null()
        }
        Err(err) => raise_vm_error(L, err),
    }
}

/// Returns the byte length of a string (converting numbers in place), border length of a table, byte size of full
/// userdata, or `0` for other values.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on number-to-string error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_objlen(L: *mut lua_State, idx: c_int) -> usize {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let Some(val) = shared.get_index(tid, idx) else {
        return 0;
    };
    match val {
        Value::String(_) => shared.with_vm_ref(|vm| vm.bytes(val).map_or(0, <[u8]>::len)),
        Value::Number(_) => {
            // Lua 5.1 converts numbers to strings in-place on `lua_objlen`.
            match shared.tolstring(tid, idx) {
                Ok(Some((_, n))) => n,
                Ok(None) => 0,
                Err(err) => raise_vm_error(L, err),
            }
        }
        Value::Table(tbl) => shared.with_vm_ref(|vm| vm.table_len(tbl).unwrap_or(0)),
        Value::Userdata(_) => shared.with_vm_ref(|vm| {
            vm.userdata_ref::<FullUserdata>(val)
                .map_or(0, |ud| ud.byte_len)
        }),
        _ => 0,
    }
}

/// Returns the `lua_CFunction` pointer if the value at `idx` is a C closure registered via `lua_pushcclosure`,
/// or `None` otherwise.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_tocfunction(L: *mut lua_State, idx: c_int) -> Option<lua_CFunction> {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let (st, shared) = (unsafe { state_ref(L) })?;
    let tid = thread_id_of(st, shared);
    let Some(Value::Function(fid)) = shared.get_index(tid, idx) else {
        return None;
    };
    shared.c_funcs.borrow().get(&fid).copied()
}

/// Returns the buffer pointer of full userdata or the raw pointer of light userdata at `idx`, or null otherwise.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_touserdata(L: *mut lua_State, idx: c_int) -> *mut c_void {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return core::ptr::null_mut();
    };
    let tid = thread_id_of(st, shared);
    let Some(val @ Value::Userdata(_)) = shared.get_index(tid, idx) else {
        return core::ptr::null_mut();
    };
    shared.with_vm_ref(|vm| {
        if let Some(full) = vm.userdata_ref::<FullUserdata>(val) {
            return full.as_mut_ptr();
        }
        if let Some(light) = vm.userdata_ref::<LightUserdata>(val) {
            return light.0 as *mut c_void;
        }
        core::ptr::null_mut()
    })
}

/// Returns the `lua_State` pointer for the coroutine thread at `idx`, or null if not a thread.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_tothread(L: *mut lua_State, idx: c_int) -> *mut lua_State {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return core::ptr::null_mut();
    };
    let tid = thread_id_of(st, shared);
    let Some(Value::Thread(target_tid)) = shared.get_index(tid, idx) else {
        return core::ptr::null_mut();
    };
    shared.thread_state_ptr(target_tid)
}

/// Compresses a 64-bit `Vm::value_identity` (`(tag << 60) ^ ((gen << 32) | index)`) into a
/// non-zero 32-bit pointer token preserving the kind tag in the top 3 bits (`1..=5`), the
/// 29-bit arena slot index, and mixing generation bits so even index `0` (`_G`) is non-NULL
/// and tables/functions never collide on 32-bit targets.
#[cfg_attr(target_pointer_width = "64", allow(dead_code))]
#[inline]
const fn identity_to_u32(id: u64) -> u32 {
    let tag = ((id >> 60) & 0x7) as u32;
    let generation = ((id >> 32) & 0x0fff_ffff) as u32;
    let index = (id & 0x1fff_ffff) as u32;
    let payload = index ^ (generation.wrapping_sub(1).wrapping_mul(0x0100_0193) & 0x1fff_ffff);
    let out = (tag << 29) | payload;
    if out == 0 { 1 } else { out }
}

#[inline]
fn identity_to_ptr(id: u64) -> *const c_void {
    #[cfg(target_pointer_width = "64")]
    {
        (id as usize) as *const c_void
    }
    #[cfg(not(target_pointer_width = "64"))]
    {
        (identity_to_u32(id) as usize) as *const c_void
    }
}

/// Returns an opaque identity pointer for userdata, thread, table, or function values at `idx` (tables and
/// functions return deterministic non-zero identity tokens rather than raw heap addresses), or null otherwise.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. Do not dereference the returned pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_topointer(L: *mut lua_State, idx: c_int) -> *const c_void {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return core::ptr::null();
    };
    let tid = thread_id_of(st, shared);
    let Some(val) = shared.get_index(tid, idx) else {
        return core::ptr::null();
    };
    match val {
        Value::Userdata(_) => {
            // SAFETY: `L` is valid.
            unsafe { lua_touserdata(L, idx).cast_const() }
        }
        Value::Thread(target_tid) => shared
            .thread_state_ptr(target_tid)
            .cast::<c_void>()
            .cast_const(),
        Value::Table(_) | Value::Function(_) => shared
            .with_vm_ref(|vm| vm.value_identity(val))
            .map_or(core::ptr::null(), identity_to_ptr),
        _ => core::ptr::null(),
    }
}

// ---------------------------------------------------------------------------
// Push functions (C -> stack)
// ---------------------------------------------------------------------------

/// Pushes `nil` onto the stack.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_pushnil(L: *mut lua_State) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let _ = shared.push_value(tid, Value::Nil);
}

/// Pushes floating-point number `n` onto the stack.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_pushnumber(L: *mut lua_State, n: lua_Number) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let _ = shared.push_value(tid, Value::Number(n));
}

/// Pushes integer `n` (converted to `lua_Number`) onto the stack.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_pushinteger(L: *mut lua_State, n: lua_Integer) {
    // SAFETY: Delegates to `lua_pushnumber` with valid `L`.
    unsafe { lua_pushnumber(L, n as lua_Number) };
}

/// Interns and pushes `len` bytes from `s` onto the stack (enforcing `Limits::string_length` and `Limits::memory`).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `len > 0` and `s` is non-null, `s` must point to at least
/// `len` readable bytes. May unwind via `extern "C-unwind"` on string-length or memory limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_pushlstring(L: *mut lua_State, s: *const c_char, len: usize) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let bytes: &[u8] = if len == 0 || s.is_null() {
        b""
    } else {
        let max_len = shared.with_vm_ref(|vm| vm.limits().string_length);
        if len > isize::MAX as usize || len > max_len {
            let err = shared
                .with_vm_host(|vm| Err::<(), _>(vm.error("string length overflow")))
                .unwrap_err();
            raise_vm_error(L, err);
        }
        // SAFETY: Checked `len <= isize::MAX` and `len > 0` and `!s.is_null()`;
        // caller guarantees `s` points to at least `len` readable bytes.
        unsafe { core::slice::from_raw_parts(s.cast::<u8>(), len) }
    };
    let val = match shared.with_vm_alloc(|vm| vm.new_string(bytes)) {
        Ok(v) => v,
        Err(err) => raise_vm_error(L, err),
    };
    if let Err(err) = shared.push_value(tid, val) {
        raise_vm_error(L, err);
    }
}

/// Pushes NUL-terminated C string `s` onto the stack (or `nil` when `s` is null).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `s` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_pushstring(L: *mut lua_State, s: *const c_char) {
    if s.is_null() {
        // Lua 5.1 spec: `lua_pushstring(L, NULL)` pushes `nil`.
        // SAFETY: `L` passed through safely.
        unsafe { lua_pushnil(L) };
        return;
    }
    // SAFETY: Caller guarantees non-null `s` is a valid NUL-terminated C string.
    let bytes = unsafe { cstr_bytes(s) }.unwrap_or(b"");
    // SAFETY: `bytes` comes from `s` with valid length.
    unsafe { lua_pushlstring(L, bytes.as_ptr().cast::<c_char>(), bytes.len()) };
}

/// Pushes `len` bytes from `s` onto `L`'s stack and returns a NUL-terminated pointer to the interned string.
///
/// # Safety
///
/// Same safety requirements as [`lua_pushlstring`].
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luagee_pushfstring_str(
    L: *mut lua_State,
    s: *const c_char,
    len: usize,
) -> *const c_char {
    // SAFETY: Pushes formatted string and returns NUL-terminated pointer from the new stack slot.
    unsafe {
        lua_pushlstring(L, s, len);
        lua_tolstring(L, -1, core::ptr::null_mut())
    }
}

/// Pops `n` upvalues from the stack and pushes a new C closure invoking `func` (or `nil` if `func` is `None`).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on limit or allocation error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_pushcclosure(
    L: *mut lua_State,
    func: Option<lua_CFunction>,
    n: c_int,
) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let Some(c_fn) = func else {
        let tid = thread_id_of(st, shared);
        let nup = n.max(0) as usize;
        let _ = shared.pop_n_values(tid, nup);
        let _ = shared.push_value(tid, Value::Nil);
        return;
    };
    let tid = thread_id_of(st, shared);
    if n > MAX_C_UPVALUES {
        let err = shared
            .with_vm_host(|vm| Err::<(), _>(vm.error("too many upvalues")))
            .unwrap_err();
        raise_vm_error(L, err);
    }
    let nup = n.max(0) as usize;
    // Read upvalues while still rooted on the C-stack so `with_vm_alloc` may safely collect if near cap.
    let user_upvalues: Vec<Value> = shared.peek_top_n(tid, nup);

    // Slot 0 of internal upvalues stores this C closure's environment table (inherited from caller C frame or Nil -> globals).
    let env_val = {
        let caller_func = {
            let stacks = shared.stacks.borrow();
            stacks.get(&tid).and_then(|s| s.frames.last()?.func)
        };
        match caller_func {
            Some(fid) => Value::Table(shared.c_closure_env(fid)),
            None => Value::Nil,
        }
    };

    let mut all_upvalues = Vec::with_capacity(1 + user_upvalues.len());
    all_upvalues.push(env_val);
    all_upvalues.extend(user_upvalues);

    let trampoline = shared.make_c_trampoline(c_fn);
    let fn_val = match shared
        .with_vm_alloc(|vm| vm.function_with_upvalues("C", trampoline.clone(), &all_upvalues))
    {
        Ok(v) => v,
        Err(err) => raise_vm_error(L, err),
    };
    let _ = shared.pop_n_values(tid, nup);
    if let Value::Function(fid) = fn_val {
        shared.register_c_func(fid, c_fn);
    }
    if let Err(err) = shared.push_value(tid, fn_val) {
        raise_vm_error(L, err);
    }
}

/// Pushes boolean `b != 0` onto the stack.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_pushboolean(L: *mut lua_State, b: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let _ = shared.push_value(tid, Value::Boolean(b != 0));
}

/// Pushes light userdata pointer `p` onto the stack (preserving pointer equality without pinning collected values).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on memory/limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_pushlightuserdata(L: *mut lua_State, p: *mut c_void) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let val = match shared.intern_light_userdata(p as usize) {
        Ok(v) => v,
        Err(err) => raise_vm_error(L, err),
    };
    if let Err(err) = shared.push_value(tid, val) {
        raise_vm_error(L, err);
    }
}

/// Pushes thread `L` onto its own stack, returning `1` if `L` is the main thread or `0` otherwise.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on memory/limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_pushthread(L: *mut lua_State) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    if let Err(err) = shared.push_value(tid, Value::Thread(tid)) {
        raise_vm_error(L, err);
    }
    c_int::from(tid == shared.main_thread)
}

// ---------------------------------------------------------------------------
// Get functions (Lua -> stack)
// ---------------------------------------------------------------------------

/// Pops a key from the stack and pushes `t[key]` for the value at `idx` (invoking `__index` metamethods).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on Lua or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_gettable(L: *mut lua_State, idx: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let obj = shared.get_index(tid, idx).unwrap_or(Value::Nil);
    // Peek key while still rooted on the C stack across `get_table` (which may invoke `__index` and GC).
    let key = shared.get_index(tid, -1).unwrap_or(Value::Nil);
    let res = shared.with_vm_call(|vm| vm.get_table(obj, key));
    let _ = shared.pop_value(tid);
    let val = match res {
        Ok(v) => v,
        Err(err) => raise_vm_error(L, err),
    };
    if let Err(err) = shared.push_value(tid, val) {
        raise_vm_error(L, err);
    }
}

/// Pushes `t[k]` for the value at `idx` and NUL-terminated field name `k` (invoking `__index` if present).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `k` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_getfield(L: *mut lua_State, idx: c_int, k: *const c_char) {
    // SAFETY: Caller passes a valid `lua_State *` (or null) and NUL-terminated key string `k`.
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let obj = shared.get_index(tid, idx).unwrap_or(Value::Nil);
    let key_bytes = unsafe { cstr_bytes(k) }.unwrap_or(b"");
    // Fast path: raw read when `obj` is a table without metatable, avoiding top-level tick-fuel cost during setup.
    let val = match obj {
        Value::Table(tbl) if shared.with_vm_ref(|vm| vm.get_metatable(obj).is_none()) => shared
            .with_vm_alloc(|vm| {
                let key = vm.new_string(key_bytes)?;
                vm.raw_get(tbl, key)
            }),
        _ => {
            let key_owned = key_bytes.to_vec();
            shared.with_vm_call(|vm| {
                let key = vm.new_string(&key_owned)?;
                vm.get_table(obj, key)
            })
        }
    };
    let val = match val {
        Ok(v) => v,
        Err(err) => raise_vm_error(L, err),
    };
    if let Err(err) = shared.push_value(tid, val) {
        raise_vm_error(L, err);
    }
}

/// Pops a key from the stack and pushes `t[key]` for the table at `idx` without invoking metamethods.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_rawget(L: *mut lua_State, idx: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let obj = shared.get_index(tid, idx).unwrap_or(Value::Nil);
    let key = shared.get_index(tid, -1).unwrap_or(Value::Nil);
    let res = match obj {
        Value::Table(tbl) => shared.with_vm_host(|vm| vm.raw_get(tbl, key)),
        _ => Ok(Value::Nil),
    };
    let _ = shared.pop_value(tid);
    let val = match res {
        Ok(v) => v,
        Err(err) => raise_vm_error(L, err),
    };
    if let Err(err) = shared.push_value(tid, val) {
        raise_vm_error(L, err);
    }
}

/// Pushes `t[n]` for the table at `idx` without invoking metamethods.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_rawgeti(L: *mut lua_State, idx: c_int, n: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let obj = shared.get_index(tid, idx).unwrap_or(Value::Nil);
    let val = match obj {
        Value::Table(tbl) => match shared.with_vm_host(|vm| vm.raw_get_i(tbl, i64::from(n))) {
            Ok(v) => v,
            Err(err) => raise_vm_error(L, err),
        },
        _ => Value::Nil,
    };
    if let Err(err) = shared.push_value(tid, val) {
        raise_vm_error(L, err);
    }
}

/// Creates a new empty table pre-sized for `narr` sequence elements and `nrec` non-sequence elements and pushes it.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on memory/limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_createtable(L: *mut lua_State, narr: c_int, nrec: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let arr = narr.max(0) as usize;
    let rec = nrec.max(0) as usize;
    let tbl = match shared.with_vm_alloc(|vm| vm.new_table_with_capacity(arr, rec)) {
        Ok(id) => Value::Table(id),
        Err(err) => raise_vm_error(L, err),
    };
    if let Err(err) = shared.push_value(tid, tbl) {
        raise_vm_error(L, err);
    }
}

/// Allocates a 16-byte-aligned full userdata block of `sz` bytes (accounted against `Limits::memory`), pushes it
/// onto the stack, and returns a pointer to its buffer.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. The returned buffer is valid while the userdata stays live
/// in Lua and may be accessed only for `sz` bytes. May unwind via `extern "C-unwind"` on memory/limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_newuserdata(L: *mut lua_State, sz: usize) -> *mut c_void {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return core::ptr::null_mut();
    };
    let tid = thread_id_of(st, shared);
    let Some((chunks, retained_bytes)) = FullUserdata::checked_layout(sz) else {
        raise_vm_error(L, LuaError::Limit(Limit::Memory));
    };
    // Reject absurd sizes against the interpreter's memory cap BEFORE allocating host memory!
    let cap = shared.with_vm_ref(|vm| vm.limits().memory);
    let ceiling = cap.saturating_add(cap / 4);
    if retained_bytes > ceiling {
        raise_vm_error(L, LuaError::Limit(Limit::Memory));
    }
    let (val, ptr) = match shared.with_vm_alloc(|vm| {
        // Check current memory + object size against ceiling before touching the host allocator
        // so OOM triggers GC first and never performs wasteful huge host allocations.
        let need = vm
            .memory()
            .saturating_add(retained_bytes)
            .saturating_add(64);
        if need > ceiling {
            return Err(LuaError::Limit(Limit::Memory));
        }
        let ud = FullUserdata::new_with_chunks(sz, chunks);
        let ptr = ud.as_mut_ptr();
        let v = vm.userdata(ud, None, retained_bytes)?;
        Ok((v, ptr))
    }) {
        Ok(pair) => pair,
        Err(err) => raise_vm_error(L, err),
    };
    if let Err(err) = shared.push_value(tid, val) {
        raise_vm_error(L, err);
    }
    ptr
}

/// Pushes the metatable of the value at `objindex` (returning `1`), or pushes nothing and returns `0` if none.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on memory/limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_getmetatable(L: *mut lua_State, objindex: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let Some(obj) = shared.get_index(tid, objindex) else {
        return 0;
    };
    let Some(mt) = shared.with_vm_ref(|vm| vm.get_metatable(obj)) else {
        return 0;
    };
    if let Err(err) = shared.push_value(tid, Value::Table(mt)) {
        raise_vm_error(L, err);
    }
    1
}

/// Pushes the environment table of the function, full userdata, or thread at `idx` (or `nil` otherwise).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on memory/limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_getfenv(L: *mut lua_State, idx: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let env_val = match shared.get_index(tid, idx) {
        Some(Value::Function(fid)) if shared.is_c_closure(fid) => {
            Value::Table(shared.c_closure_env(fid))
        }
        Some(val) if shared.value_type_tag(val) == LUA_TLIGHTUSERDATA => Value::Nil,
        Some(val) => match shared.with_vm_ref(|vm| vm.get_fenv(val)) {
            Some(tbl) => Value::Table(tbl),
            None => Value::Nil,
        },
        None => Value::Nil,
    };
    if let Err(err) = shared.push_value(tid, env_val) {
        raise_vm_error(L, err);
    }
}

// ---------------------------------------------------------------------------
// Set functions (stack -> Lua)
// ---------------------------------------------------------------------------

/// Pops value and key from the stack and assigns `t[key] = value` on the value at `idx` (invoking `__newindex`).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on Lua or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_settable(L: *mut lua_State, idx: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let obj = shared.get_index(tid, idx).unwrap_or(Value::Nil);
    // Peek value and key while still rooted on the C stack across `set_table`.
    let val = shared.get_index(tid, -1).unwrap_or(Value::Nil);
    let key = shared.get_index(tid, -2).unwrap_or(Value::Nil);
    let res = shared.with_vm_call(|vm| vm.set_table(obj, key, val));
    let _ = shared.pop_n_values(tid, 2);
    if let Err(err) = res {
        raise_vm_error(L, err);
    }
}

/// Pops a value from the stack and assigns `t[k] = value` on the value at `idx` (invoking `__newindex` if present).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `k` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_setfield(L: *mut lua_State, idx: c_int, k: *const c_char) {
    // SAFETY: Caller passes a valid `lua_State *` (or null) and NUL-terminated key string `k`.
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let obj = shared.get_index(tid, idx).unwrap_or(Value::Nil);
    // Peek value while still rooted on the stack so `with_vm_alloc` may safely collect if needed.
    let val = shared.get_index(tid, -1).unwrap_or(Value::Nil);
    let key_bytes = unsafe { cstr_bytes(k) }.unwrap_or(b"");
    // Fast path: raw write when `obj` is a table without metatable, avoiding top-level tick-fuel cost during setup.
    let res = match obj {
        Value::Table(tbl) if shared.with_vm_ref(|vm| vm.get_metatable(obj).is_none()) => {
            shared.with_vm_alloc(|vm| vm.raw_set_field(tbl, key_bytes, val))
        }
        _ => {
            let key_owned = key_bytes.to_vec();
            shared.with_vm_call(|vm| {
                let key = vm.new_string(&key_owned)?;
                vm.set_table(obj, key, val)
            })
        }
    };
    let _ = shared.pop_value(tid);
    if let Err(err) = res {
        raise_vm_error(L, err);
    }
}

/// Pops value and key from the stack and assigns `t[key] = value` on the table at `idx` without metamethods.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on invalid key or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_rawset(L: *mut lua_State, idx: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let obj = shared.get_index(tid, idx).unwrap_or(Value::Nil);
    let val = shared.get_index(tid, -1).unwrap_or(Value::Nil);
    let key = shared.get_index(tid, -2).unwrap_or(Value::Nil);
    let res = if let Value::Table(tbl) = obj {
        shared.with_vm_alloc(|vm| vm.raw_set(tbl, key, val))
    } else {
        Ok(())
    };
    let _ = shared.pop_n_values(tid, 2);
    if let Err(err) = res {
        raise_vm_error(L, err);
    }
}

/// Pops a value from the stack and assigns `t[n] = value` on the table at `idx` without metamethods.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on memory/limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_rawseti(L: *mut lua_State, idx: c_int, n: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let obj = shared.get_index(tid, idx).unwrap_or(Value::Nil);
    let val = shared.get_index(tid, -1).unwrap_or(Value::Nil);
    let res = if let Value::Table(tbl) = obj {
        shared.with_vm_alloc(|vm| vm.raw_set_i(tbl, i64::from(n), val))
    } else {
        Ok(())
    };
    let _ = shared.pop_value(tid);
    if let Err(err) = res {
        raise_vm_error(L, err);
    }
}

/// Pops a table (or `nil`) from the stack and sets it as the metatable of the value at `objindex`.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_setmetatable(L: *mut lua_State, objindex: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let obj = shared.get_index(tid, objindex).unwrap_or(Value::Nil);
    let mt_val = shared.pop_value(tid).unwrap_or(Value::Nil);
    let mt = match mt_val {
        Value::Nil => None,
        Value::Table(t) => Some(t),
        _ => return 0,
    };
    // Light userdata do not have per-object metatables in Lua 5.1.
    if shared.value_type_tag(obj) == LUA_TLIGHTUSERDATA {
        return 0;
    }
    match shared.with_vm_host(|vm| vm.set_value_metatable(obj, mt)) {
        Ok(ok) => c_int::from(ok),
        Err(err) => raise_vm_error(L, err),
    }
}

/// Pops a table from the stack and sets it as the environment of the function, full userdata, or thread at `idx`
/// (returning `1` on success, `0` otherwise).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_setfenv(L: *mut lua_State, idx: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let obj = shared.get_index(tid, idx).unwrap_or(Value::Nil);
    let env_val = shared.pop_value(tid).unwrap_or(Value::Nil);
    let Value::Table(env_tbl) = env_val else {
        return 0;
    };
    // Light userdata do not have environments in Lua 5.1.
    if shared.value_type_tag(obj) == LUA_TLIGHTUSERDATA {
        return 0;
    }
    if let Value::Function(fid) = obj
        && shared.is_c_closure(fid)
    {
        return match shared.with_vm_host(|vm| vm.set_upvalue(obj, 0, env_val)) {
            Ok(Some(_)) => 1,
            Ok(None) => 0,
            Err(err) => raise_vm_error(L, err),
        };
    }
    match shared.with_vm_host(|vm| vm.set_fenv(obj, env_tbl)) {
        Ok(ok) => c_int::from(ok),
        Err(err) => raise_vm_error(L, err),
    }
}

// ---------------------------------------------------------------------------
// Load and call functions
// ---------------------------------------------------------------------------

/// Calls a function with `nargs` arguments and adjusts results to `nresults` (or [`LUA_MULTRET`]).
/// Propagates runtime or limit errors via `extern "C-unwind"`.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_call(L: *mut lua_State, nargs: c_int, nresults: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let n = nargs.max(0) as usize;
    let want = n.saturating_add(1);
    // Keep function and arguments GC-rooted on the C stack across `do_pcall`.
    let mut peeked = shared.peek_top_n(tid, want);
    let consumed = peeked.len();
    let func = if peeked.is_empty() {
        Value::Nil
    } else {
        peeked.remove(0)
    };
    let outcome = shared.do_pcall(func, &peeked, Value::Nil);
    let _ = shared.pop_n_values(tid, consumed);
    match outcome {
        Ok(PcallOutcome::Ok(results)) => {
            push_adjusted_results(L, tid, shared, &results, nresults);
        }
        Ok(PcallOutcome::Err(err_val) | PcallOutcome::HandlerErr(err_val)) => {
            if shared.push_value(tid, err_val).is_err() {
                shared.push_oom_string(tid);
            }
            raise_top_error(L, true);
        }
        Ok(_) => {
            shared.push_host_error(tid, "unrecognized protected call outcome");
            raise_top_error(L, false);
        }
        Err(limit) => raise_vm_error(L, LuaError::Limit(limit)),
    }
}

/// Calls a function in protected mode with `nargs` arguments, `nresults` results, and optional error handler at
/// `errfunc` (`0` for none). Returns [`LUA_OK`], [`LUA_ERRRUN`], [`LUA_ERRMEM`], or [`LUA_ERRERR`].
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_pcall(
    L: *mut lua_State,
    nargs: c_int,
    nresults: c_int,
    errfunc: c_int,
) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return LUA_ERRRUN;
    };
    if nargs < 0 {
        return LUA_ERRRUN;
    }
    let tid = thread_id_of(st, shared);
    let (handler, nil_errfunc) = if errfunc != 0 {
        match shared.get_index(tid, errfunc) {
            Some(v) if !matches!(v, Value::Nil) => (v, false),
            _ => (Value::Nil, true),
        }
    } else {
        (Value::Nil, false)
    };
    let n = nargs as usize;
    let want = n.saturating_add(1);
    let mut peeked = shared.peek_top_n(tid, want);
    if peeked.is_empty() {
        if nil_errfunc {
            shared.push_err_in_err(tid);
            return LUA_ERRERR;
        }
        if !matches!(handler, Value::Nil) {
            return match shared.do_pcall(Value::Nil, &[], handler) {
                Ok(PcallOutcome::Ok(_)) => LUA_OK,
                Ok(PcallOutcome::Err(err_val)) => {
                    if shared.push_value(tid, err_val).is_err() {
                        shared.push_oom_string(tid);
                        return LUA_ERRMEM;
                    }
                    LUA_ERRRUN
                }
                Ok(PcallOutcome::HandlerErr(err_val)) => {
                    if shared.push_value(tid, err_val).is_err() {
                        shared.push_oom_string(tid);
                        return LUA_ERRMEM;
                    }
                    LUA_ERRERR
                }
                Ok(_) => shared.push_host_error(tid, "unrecognized protected call outcome"),
                Err(limit) => {
                    shared.push_limit_message(tid, limit);
                    limit_to_status(limit)
                }
            };
        }
        if let Ok(msg) = shared.with_vm_host(|vm| vm.new_string(b"attempt to call a nil value")) {
            let _ = shared.push_value(tid, msg);
        }
        return LUA_ERRRUN;
    }
    let consumed = peeked.len();
    let func = peeked.remove(0);

    let outcome = shared.do_pcall(func, &peeked, handler);
    let _ = shared.pop_n_values(tid, consumed);

    match outcome {
        Ok(PcallOutcome::Ok(results)) => {
            if let Err(limit) = try_push_adjusted_results(tid, shared, &results, nresults) {
                shared.push_limit_message(tid, limit);
                return limit_to_status(limit);
            }
            LUA_OK
        }
        Ok(PcallOutcome::Err(_)) if nil_errfunc => {
            // Per Lua 5.1, `errfunc != 0` pointing to `nil` (or an invalid slot) triggers an error
            // in error handling (`LUA_ERRERR`, `"error in error handling"`).
            shared.push_err_in_err(tid);
            LUA_ERRERR
        }
        Ok(PcallOutcome::Err(err_val)) => {
            if shared.push_value(tid, err_val).is_err() {
                shared.push_oom_string(tid);
                return LUA_ERRMEM;
            }
            LUA_ERRRUN
        }
        Ok(PcallOutcome::HandlerErr(err_val)) => {
            if shared.push_value(tid, err_val).is_err() {
                shared.push_oom_string(tid);
                return LUA_ERRMEM;
            }
            LUA_ERRERR
        }
        Ok(_) => shared.push_host_error(tid, "unrecognized protected call outcome"),
        Err(limit) => {
            shared.push_limit_message(tid, limit);
            limit_to_status(limit)
        }
    }
}

/// Calls C function `func` in protected mode with light userdata `ud` as its sole argument.
/// Returns [`LUA_OK`], [`LUA_ERRRUN`], or [`LUA_ERRMEM`].
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. `func` must obey the `lua_CFunction` ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_cpcall(
    L: *mut lua_State,
    func: Option<lua_CFunction>,
    ud: *mut c_void,
) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return LUA_ERRRUN;
    };
    let Some(c_fn) = func else {
        return LUA_ERRRUN;
    };
    let tid = thread_id_of(st, shared);

    if shared.in_c_call_depth() >= MAX_C_CALL_DEPTH {
        if let Ok(msg) = shared.with_vm_host(|vm| vm.new_string(b"C stack overflow")) {
            let _ = shared.push_value(tid, msg);
        } else {
            shared.push_oom_string(tid);
        }
        return LUA_ERRRUN;
    }
    if let Err(LuaError::Limit(limit)) = shared.check_stack_grow(tid, 1) {
        shared.push_limit_message(tid, limit);
        return limit_to_status(limit);
    }

    let ud_val = match shared.intern_light_userdata(ud as usize) {
        Ok(v) => v,
        Err(LuaError::Limit(limit)) => {
            shared.push_limit_message(tid, limit);
            return limit_to_status(limit);
        }
        Err(LuaError::Runtime(thrown)) => {
            let _ = shared.push_value(tid, thrown.value);
            return LUA_ERRRUN;
        }
        Err(error) => return shared.push_host_error(tid, &error.to_string()),
    };
    let ud_root = match shared.root_value(ud_val) {
        Ok(r) => r,
        Err(LuaError::Limit(limit)) => {
            shared.push_limit_message(tid, limit);
            return limit_to_status(limit);
        }
        Err(LuaError::Runtime(thrown)) => {
            let _ = shared.push_value(tid, thrown.value);
            return LUA_ERRRUN;
        }
        Err(error) => return shared.push_host_error(tid, &error.to_string()),
    };

    let frame_base = {
        let mut stacks = shared.stacks.borrow_mut();
        let stack = stacks.entry(tid).or_insert_with(ThreadCStack::new);
        let base = stack.slots.len();
        stack.frames.push(CFrame::new(base, None, false));
        stack.slots.push(StackSlot {
            value: ud_val,
            root: ud_root,
        });
        base
    };
    shared.add_cstack_slots(1);

    let _c_call_guard = CCallGuard::enter(shared);
    let _guard = ProtectedGuard::enter(shared);
    let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: Invoking user-supplied `lua_CFunction` inside a protected `catch_unwind` frame.
        unsafe { c_fn(L) }
    }));
    drop(_guard);
    drop(_c_call_guard);

    let (top_val, drained, freed_cstr_bytes) = {
        let mut stacks = shared.stacks.borrow_mut();
        let stack = stacks
            .get_mut(&tid)
            .expect("thread C-stack exists for cpcall frame");
        let freed_cstr = stack.frames.pop().map_or(0, |f| f.temp_cstrs_bytes);
        let top = if stack.slots.len() > frame_base {
            stack.slots.last().map_or(Value::Nil, |s| s.value)
        } else {
            Value::Nil
        };
        let drained: Vec<StackSlot> = stack.slots.drain(frame_base..).collect();
        (top, drained, freed_cstr)
    };
    shared.sub_cstack_slots(drained.len());
    shared.sub_cstr_bytes(freed_cstr_bytes);

    match res {
        Ok(_) => {
            shared.unroot_slots(drained);
            LUA_OK
        }
        Err(payload) => {
            if let Some(raise) = payload.downcast_ref::<LuaRaise>() {
                let err_val = if raise.tid != tid {
                    shared.pop_value(raise.tid).unwrap_or(top_val)
                } else {
                    top_val
                };
                // Push error onto caller's stack BEFORE freeing old frame roots so it remains rooted.
                let pushed = shared.push_value(tid, err_val);
                shared.unroot_slots(drained);
                if pushed.is_err() {
                    shared.push_oom_string(tid);
                    return LUA_ERRMEM;
                }
                LUA_ERRRUN
            } else if let Some(limit) = payload.downcast_ref::<LuaLimitRaise>() {
                shared.unroot_slots(drained);
                shared.push_limit_message(tid, limit.0);
                limit_to_status(limit.0)
            } else {
                shared.unroot_slots(drained);
                if let Ok(msg) =
                    shared.with_vm_host(|vm| vm.new_string(b"unexpected panic in lua_cpcall"))
                {
                    let _ = shared.push_value(tid, msg);
                }
                LUA_ERRRUN
            }
        }
    }
}

/// Loads a Lua source chunk from `reader` (passing `dt`) named `chunkname`, pushing the compiled function or an
/// error message. Binary bytecode chunks are rejected with [`LUA_ERRSYNTAX`].
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. `reader` must return null/0 or a pointer valid for the
/// returned byte length. If `chunkname` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_load(
    L: *mut lua_State,
    reader: Option<lua_Reader>,
    dt: *mut c_void,
    chunkname: *const c_char,
) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return LUA_ERRMEM;
    };
    let Some(read_fn) = reader else {
        return LUA_ERRSYNTAX;
    };
    let tid = thread_id_of(st, shared);
    if shared.in_c_call_depth() >= MAX_C_CALL_DEPTH {
        if let Ok(msg) = shared.with_vm_host(|vm| vm.new_string(b"C stack overflow")) {
            let _ = shared.push_value(tid, msg);
        } else {
            shared.push_oom_string(tid);
        }
        return LUA_ERRRUN;
    }
    let max_size = shared.with_vm_ref(|vm| vm.limits().module_size);
    let mut source = Vec::new();
    struct ReaderDepthGuard<'a> {
        shared: &'a crate::state::SharedState,
        tid: luagee::ThreadId,
    }
    impl Drop for ReaderDepthGuard<'_> {
        fn drop(&mut self) {
            if let Some(stack) = self.shared.stacks.borrow_mut().get_mut(&self.tid) {
                stack.reader_depth = stack.reader_depth.saturating_sub(1);
            }
        }
    }
    {
        let mut stacks = shared.stacks.borrow_mut();
        let stack = stacks.entry(tid).or_insert_with(ThreadCStack::new);
        stack.reader_depth = stack.reader_depth.saturating_add(1);
    }
    let read_res = {
        let _reader_guard = ReaderDepthGuard { shared, tid };
        let _c_call_guard = CCallGuard::enter(shared);
        let _guard = ProtectedGuard::enter(shared);
        std::panic::catch_unwind(AssertUnwindSafe(|| -> Result<(), Limit> {
            loop {
                let mut sz: usize = 0;
                // SAFETY: Calling user-supplied `lua_Reader` with valid `L`, `dt`, and writable `&mut sz`
                // inside `catch_unwind` so a reader raising `lua_error` never aborts across `extern "C"`.
                let ptr = unsafe { read_fn(L, dt, &mut sz) };
                if ptr.is_null() || sz == 0 {
                    break;
                }
                let Some(next_len) = source.len().checked_add(sz) else {
                    return Err(Limit::ModuleSize);
                };
                if sz > isize::MAX as usize || next_len > max_size {
                    return Err(Limit::ModuleSize);
                }
                if shared.check_capi_memory(next_len).is_err() {
                    return Err(Limit::Memory);
                }
                // SAFETY: Checked `sz <= isize::MAX`, `sz > 0`, `!ptr.is_null()`;
                // `lua_Reader` contract guarantees `ptr` is valid for `sz` bytes.
                let chunk = unsafe { core::slice::from_raw_parts(ptr.cast::<u8>(), sz) };
                source.extend_from_slice(chunk);
            }
            Ok(())
        }))
    };
    match read_res {
        Ok(Ok(())) => {}
        Ok(Err(limit)) => {
            shared.push_limit_message(tid, limit);
            return LUA_ERRMEM;
        }
        Err(payload) => {
            if let Some(raise) = payload.downcast_ref::<LuaRaise>() {
                if raise.tid != tid
                    && let Some(err_val) = shared.pop_value(raise.tid)
                    && shared.push_value(tid, err_val).is_err()
                {
                    shared.push_oom_string(tid);
                    return LUA_ERRMEM;
                }
                return LUA_ERRRUN;
            }
            if let Some(limit) = payload.downcast_ref::<LuaLimitRaise>() {
                shared.push_limit_message(tid, limit.0);
                return limit_to_status(limit.0);
            }
            if let Ok(msg) =
                shared.with_vm_host(|vm| vm.new_string(b"unexpected panic in lua_Reader"))
            {
                let _ = shared.push_value(tid, msg);
            }
            return LUA_ERRRUN;
        }
    }
    // SAFETY: Caller passes null or NUL-terminated C string for `chunkname`.
    let name_str = unsafe { cstr_bytes(chunkname) }
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_else(|| "?".to_owned());

    load_source_bytes(tid, shared, &name_str, &source)
}

/// Shared source compilation helper used by `lua_load`, `luaL_loadbuffer`, `luaL_loadstring`, `luaL_loadfile`.
pub(crate) fn load_source_bytes(
    tid: luagee::ThreadId,
    shared: &crate::state::SharedState,
    chunk_name: &str,
    source: &[u8],
) -> c_int {
    let compiled = shared.with_vm_host(|vm| vm.load_chunk(chunk_name, source));
    match compiled {
        Ok(Ok(func)) => {
            if shared.push_value(tid, func).is_err() {
                shared.push_oom_string(tid);
                return LUA_ERRMEM;
            }
            LUA_OK
        }
        Ok(Err(syntax_msg)) => {
            match shared.with_vm_host(|vm| vm.new_string(syntax_msg.as_bytes())) {
                Ok(msg_val) => {
                    if shared.push_value(tid, msg_val).is_err() {
                        shared.push_oom_string(tid);
                        return LUA_ERRMEM;
                    }
                }
                Err(_) => shared.push_oom_string(tid),
            }
            LUA_ERRSYNTAX
        }
        Err(LuaError::Limit(limit)) => {
            shared.push_limit_message(tid, limit);
            LUA_ERRMEM
        }
        Err(LuaError::Runtime(thrown)) => {
            if shared.push_value(tid, thrown.value).is_err() {
                shared.push_oom_string(tid);
                return LUA_ERRMEM;
            }
            LUA_ERRSYNTAX
        }
        Err(error) => shared.push_host_error(tid, &error.to_string()),
    }
}

fn push_adjusted_results(
    L: *mut lua_State,
    tid: luagee::ThreadId,
    shared: &crate::state::SharedState,
    results: &[Value],
    nresults: c_int,
) {
    if let Err(limit) = try_push_adjusted_results(tid, shared, results, nresults) {
        raise_vm_error(L, LuaError::Limit(limit));
    }
}

fn try_push_adjusted_results(
    tid: luagee::ThreadId,
    shared: &crate::state::SharedState,
    results: &[Value],
    nresults: c_int,
) -> Result<(), Limit> {
    let want = if nresults == LUA_MULTRET {
        results.len()
    } else if nresults > 0 {
        nresults as usize
    } else {
        return Ok(());
    };
    let cur = shared
        .stacks
        .borrow()
        .get(&tid)
        .map_or(0, |s| s.slots.len());
    if cur
        .checked_add(want)
        .is_none_or(|total| total > LUAI_MAXSTACK)
    {
        return Err(Limit::Memory);
    }
    let Some(want_bytes) = want.checked_mul(core::mem::size_of::<StackSlot>()) else {
        return Err(Limit::Memory);
    };
    let cap = shared.with_vm_ref(|vm| vm.limits().memory);
    let ceiling = cap.saturating_add(cap / 4);
    if want_bytes > ceiling {
        return Err(Limit::Memory);
    }
    // Root all kept result values BEFORE any GC-capable memory check so unrooted handles cannot be swept.
    let kept = results.len().min(want);
    let mut slots: Vec<StackSlot> = Vec::with_capacity(want);
    for &v in &results[..kept] {
        let root = match shared.root_value(v) {
            Ok(r) => r,
            Err(err) => {
                shared.unroot_slots(slots);
                return Err(match err {
                    LuaError::Limit(l) => l,
                    _ => Limit::Memory,
                });
            }
        };
        slots.push(StackSlot { value: v, root });
    }
    if let Err(err) = shared.check_capi_memory(want_bytes) {
        shared.unroot_slots(slots);
        return Err(match err {
            LuaError::Limit(l) => l,
            _ => Limit::Memory,
        });
    }
    for _ in kept..want {
        slots.push(StackSlot::primitive(Value::Nil));
    }
    let added = slots.len();
    {
        let mut stacks = shared.stacks.borrow_mut();
        let stack = stacks.entry(tid).or_insert_with(ThreadCStack::new);
        stack.slots.extend(slots);
    }
    shared.add_cstack_slots(added);
    Ok(())
}

// ---------------------------------------------------------------------------
// Coroutine functions
// ---------------------------------------------------------------------------

/// Marks the current coroutine C frame as yielding `nresults` values; must be returned directly by the C function.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` if yielding is illegal.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_yield(L: *mut lua_State, nresults: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let (current_tid, yieldable) =
        shared.with_vm_ref(|vm| (vm.current_thread(), vm.is_yieldable()));
    let frame_allows_yield = {
        let stacks = shared.stacks.borrow();
        stacks
            .get(&tid)
            .is_some_and(|s| s.reader_depth == 0 && s.frames.last().is_some_and(|f| f.allow_yield))
    };
    if tid != current_tid || !yieldable || !frame_allows_yield {
        let msg = if tid == shared.main_thread {
            b"attempt to yield from outside a coroutine".as_slice()
        } else {
            b"attempt to yield across metamethod/C-call boundary".as_slice()
        };
        let err = match shared.with_vm_host(|vm| vm.new_string(msg)) {
            Ok(v) => v,
            Err(e) => raise_vm_error(L, e),
        };
        let _ = shared.push_value(tid, err);
        raise_top_error(L, true);
    }
    let want = nresults.max(0) as usize;
    let mut stacks = shared.stacks.borrow_mut();
    if let Some(stack) = stacks.get_mut(&tid)
        && let Some(frame) = stack.frames.last_mut()
    {
        frame.yielded = true;
        frame.yield_nresults = want;
    }
    want as c_int
}

/// Starts or resumes coroutine `L` with `narg` arguments on its stack, returning [`LUA_OK`], [`LUA_YIELD`],
/// [`LUA_ERRRUN`], or [`LUA_ERRMEM`].
///
/// # Safety
///
/// `L` must be null or a valid live coroutine `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_resume(L: *mut lua_State, narg: c_int) -> c_int {
    // SAFETY: Caller passes a valid coroutine `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return LUA_ERRRUN;
    };
    let tid = thread_id_of(st, shared);
    struct ResumeGuard<'a> {
        shared: &'a crate::state::SharedState,
        tid: luagee::ThreadId,
    }
    impl Drop for ResumeGuard<'_> {
        fn drop(&mut self) {
            if let Some(stack) = self.shared.stacks.borrow_mut().get_mut(&self.tid) {
                stack.active_resumes = stack.active_resumes.saturating_sub(1);
            }
        }
    }
    {
        let mut stacks = shared.stacks.borrow_mut();
        let stack = stacks.entry(tid).or_insert_with(ThreadCStack::new);
        stack.active_resumes = stack.active_resumes.saturating_add(1);
    }
    let _resume_guard = ResumeGuard { shared, tid };
    let status = shared.with_vm_ref(|vm| vm.thread_status(tid));
    let n = narg.max(0) as usize;

    let (func_opt, args, consumed) = match status {
        Some(ThreadStatusKind::Fresh) => {
            let mut peeked = shared.peek_top_n(tid, n.saturating_add(1));
            let consumed = peeked.len();
            let func = if peeked.is_empty() {
                None
            } else {
                Some(peeked.remove(0))
            };
            (func, peeked, consumed)
        }
        _ => {
            let args = shared.peek_top_n(tid, n);
            let consumed = args.len();
            (None, args, consumed)
        }
    };

    match shared.do_resume(tid, func_opt, &args) {
        Ok(ResumeOutcome::Yielded(vals)) => {
            clear_thread_frame_stack(tid, shared);
            if let Err(limit) = try_push_adjusted_results(tid, shared, &vals, LUA_MULTRET) {
                set_thread_status(tid, shared, limit_to_status(limit));
                shared.push_limit_message(tid, limit);
                return limit_to_status(limit);
            }
            set_thread_status(tid, shared, LUA_YIELD);
            LUA_YIELD
        }
        Ok(ResumeOutcome::Returned(vals)) => {
            clear_thread_frame_stack(tid, shared);
            if let Err(limit) = try_push_adjusted_results(tid, shared, &vals, LUA_MULTRET) {
                set_thread_status(tid, shared, limit_to_status(limit));
                shared.push_limit_message(tid, limit);
                return limit_to_status(limit);
            }
            set_thread_status(tid, shared, LUA_OK);
            LUA_OK
        }
        Ok(ResumeOutcome::Error(err_val)) => {
            if matches!(
                status,
                Some(ThreadStatusKind::Fresh | ThreadStatusKind::Suspended)
            ) {
                let _ = shared.pop_n_values(tid, consumed);
            }
            if shared.push_value(tid, err_val).is_err() {
                shared.push_oom_string(tid);
                set_thread_status(tid, shared, LUA_ERRMEM);
                return LUA_ERRMEM;
            }
            set_thread_status(tid, shared, LUA_ERRRUN);
            LUA_ERRRUN
        }
        Ok(_) => {
            let _ = shared.pop_n_values(tid, consumed);
            let code = shared.push_host_error(tid, "unrecognized coroutine resume outcome");
            set_thread_status(tid, shared, code);
            code
        }
        Err(limit) => {
            if matches!(
                status,
                Some(ThreadStatusKind::Fresh | ThreadStatusKind::Suspended)
            ) {
                let _ = shared.pop_n_values(tid, consumed);
            }
            let code = limit_to_status(limit);
            set_thread_status(tid, shared, code);
            shared.push_limit_message(tid, limit);
            code
        }
    }
}

fn clear_thread_frame_stack(tid: luagee::ThreadId, shared: &crate::state::SharedState) {
    let drained: Vec<StackSlot> = {
        let mut stacks = shared.stacks.borrow_mut();
        let Some(stack) = stacks.get_mut(&tid) else {
            return;
        };
        let base = stack.base();
        stack.slots.drain(base..).collect()
    };
    if !drained.is_empty() {
        shared.sub_cstack_slots(drained.len());
        shared.unroot_slots(drained);
    }
}

fn set_thread_status(tid: luagee::ThreadId, shared: &crate::state::SharedState, code: c_int) {
    let mut stacks = shared.stacks.borrow_mut();
    let stack = stacks.entry(tid).or_insert_with(ThreadCStack::new);
    stack.status = code;
}

/// Returns the status of thread `L` ([`LUA_OK`], [`LUA_YIELD`], or an error code).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_status(L: *mut lua_State) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return LUA_OK;
    };
    compute_thread_status(st, shared)
}

// ---------------------------------------------------------------------------
// Garbage collection
// ---------------------------------------------------------------------------

/// Controls or queries the garbage collector according to `what` (`LUA_GC*`) and `data`.
/// `LUA_GCSTOP`, `LUA_GCRESTART`, `LUA_GCSETPAUSE`, and `LUA_GCSETSTEPMUL` are sandbox no-ops.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` if finalizers hit limits.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_gc(L: *mut lua_State, what: c_int, data: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((_, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    match what {
        LUA_GCSTOP | LUA_GCRESTART => 0,
        LUA_GCCOLLECT => {
            if let Err(err) = shared.with_vm_host(Vm::gc_collect_without_finalizers) {
                raise_vm_error(L, err);
            }
            shared.prune_str_cstrs();
            if shared.with_vm_ref(Vm::has_pending_finalizers) {
                if let Err(err) = shared.with_vm_call(Vm::run_pending_finalizers) {
                    raise_vm_error(L, err);
                }
                shared.prune_str_cstrs();
            }
            0
        }
        LUA_GCCOUNT => {
            let mem = shared.with_vm_ref(Vm::memory);
            (mem / 1024) as c_int
        }
        LUA_GCCOUNTB => {
            let mem = shared.with_vm_ref(Vm::memory);
            (mem % 1024) as c_int
        }
        LUA_GCSTEP => {
            let budget = if data > 0 {
                (data as usize).saturating_mul(256)
            } else {
                256
            };
            if shared.in_callback() {
                match shared.with_vm_call(|vm| vm.gc_step(budget)) {
                    Ok(done) => c_int::from(done),
                    Err(err) => raise_vm_error(L, err),
                }
            } else if shared.with_vm_ref(Vm::has_idle_pending_finalizers) {
                match shared.with_vm_call(Vm::run_one_pending_finalizer) {
                    Ok(empty) => c_int::from(empty),
                    Err(err) => raise_vm_error(L, err),
                }
            } else {
                let mut done = match shared.with_vm_host(|vm| vm.gc_step_without_finalizers(budget))
                {
                    Ok(done) => done,
                    Err(err) => raise_vm_error(L, err),
                };
                if done && shared.with_vm_ref(Vm::has_pending_finalizers) {
                    done = match shared.with_vm_call(Vm::run_one_pending_finalizer) {
                        Ok(empty) => empty,
                        Err(err) => raise_vm_error(L, err),
                    };
                }
                c_int::from(done)
            }
        }
        LUA_GCSETPAUSE | LUA_GCSETSTEPMUL => 200,
        _ => -1,
    }
}

// ---------------------------------------------------------------------------
// Miscellaneous functions
// ---------------------------------------------------------------------------

/// Raises the value on top of `L`'s stack as a Lua error via `extern "C-unwind"` (never returns).
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_error(L: *mut lua_State) -> c_int {
    raise_top_error(L, true)
}

/// Pops a key and pushes the next `(key, value)` pair from table `idx` in deterministic insertion order
/// (returning `1`), or returns `0` at end of traversal.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on non-table or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_next(L: *mut lua_State, idx: c_int) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let obj = shared.get_index(tid, idx).unwrap_or(Value::Nil);
    let key = shared.get_index(tid, -1).unwrap_or(Value::Nil);
    let Value::Table(tbl) = obj else {
        let _ = shared.pop_value(tid);
        let err = match shared.with_vm_host(|vm| vm.new_string(b"table expected to 'lua_next'")) {
            Ok(v) => v,
            Err(e) => raise_vm_error(L, e),
        };
        let _ = shared.push_value(tid, err);
        raise_top_error(L, true);
    };
    let next_res = shared.with_vm_host(|vm| vm.raw_next(tbl, key));
    let _ = shared.pop_value(tid);
    match next_res {
        Ok(Some((k, v))) => {
            if let Err(err) = shared.push_two_values(tid, k, v) {
                raise_vm_error(L, err);
            }
            1
        }
        Ok(None) => 0,
        Err(err) => raise_vm_error(L, err),
    }
}

/// Concatenates the top `n` values on the stack (invoking `__concat` if present), replacing them with the result.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on Lua or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_concat(L: *mut lua_State, n: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    if n <= 0 {
        let empty = match shared.with_vm_host(|vm| vm.new_string(b"")) {
            Ok(v) => v,
            Err(err) => raise_vm_error(L, err),
        };
        if let Err(err) = shared.push_value(tid, empty) {
            raise_vm_error(L, err);
        }
        return;
    }
    if n == 1 {
        return;
    }
    let values = shared.peek_top_n(tid, n as usize);
    let consumed = values.len();
    let res = shared.with_vm_call(|vm| vm.concat_values(&values));
    let _ = shared.pop_n_values(tid, consumed);
    let res = match res {
        Ok(v) => v,
        Err(err) => raise_vm_error(L, err),
    };
    if let Err(err) = shared.push_value(tid, res) {
        raise_vm_error(L, err);
    }
}

/// Returns the allocator callback previously registered on `L`, optionally writing its user-data pointer to `ud`.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `ud` is non-null, it must be valid for writes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_getallocf(
    L: *mut lua_State,
    ud: *mut *mut c_void,
) -> Option<lua_Alloc> {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let (_, shared) = (unsafe { state_ref(L) })?;
    if !ud.is_null() {
        // SAFETY: Checked `ud` is non-null.
        unsafe { *ud = shared.alloc_ud.get() };
    }
    shared.allocf.get()
}

/// Stores `(f, ud)` for [`lua_getallocf`] (actual heap allocation remains under `luagee`'s deterministic cap).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_setallocf(L: *mut lua_State, f: Option<lua_Alloc>, ud: *mut c_void) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((_, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    shared.allocf.set(f);
    shared.alloc_ud.set(ud);
}

// ---------------------------------------------------------------------------
// Debug API
// ---------------------------------------------------------------------------

/// Populates `ar->i_ci` for call-stack level `level` (`0` is the active frame), returning `1` if present or `0`.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `ar` is non-null, it must be valid for writes of `lua_Debug`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lua_getstack(
    L: *mut lua_State,
    level: c_int,
    ar: *mut lua_Debug,
) -> c_int {
    if level < 0 || ar.is_null() {
        return 0;
    }
    // SAFETY: Caller passes a valid `lua_State *` (or null) and non-null `ar`.
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let (current_tid, lua_frames) =
        shared.with_vm_ref(|vm| (vm.current_thread(), vm.frame_count()));
    if tid != current_tid {
        return 0;
    }
    let in_cb = shared.in_callback();
    let ci = if in_cb {
        if level == 0 {
            0
        } else if (level as usize - 1) < lua_frames {
            level
        } else {
            return 0;
        }
    } else if (level as usize) < lua_frames {
        level + 1
    } else {
        return 0;
    };
    // SAFETY: `ar` was checked non-null.
    unsafe { (*ar).i_ci = ci };
    1
}

/// Fills fields of `ar` selected by `what` (`>`, `S`, `l`, `u`, `n`, `f`, `L`), returning `1` if all options
/// were recognized or `0` otherwise.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `what` is non-null, it must be a valid NUL-terminated
/// C string. If `ar` is non-null, it must be valid for reads and writes of `lua_Debug`.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_getinfo(
    L: *mut lua_State,
    what: *const c_char,
    ar: *mut lua_Debug,
) -> c_int {
    if what.is_null() || ar.is_null() {
        return 0;
    }
    // SAFETY: Caller passes valid `lua_State *`, NUL-terminated `what`, and non-null `ar`.
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let what_bytes = unsafe { cstr_bytes(what) }.unwrap_or(b"");

    let (opts, info, anonymous_native) = if let Some(rest) = what_bytes.strip_prefix(b">") {
        let func = shared.pop_value(tid).unwrap_or(Value::Nil);
        let info = shared.with_vm_ref(|vm| vm.debug_info_of(func));
        (rest, info, false)
    } else {
        // SAFETY: ar was checked non-null.
        let ci = unsafe { (*ar).i_ci };
        if ci == 0 {
            let active_fn = {
                let stacks = shared.stacks.borrow();
                stacks
                    .get(&tid)
                    .and_then(|s| s.frames.last()?.func)
                    .map(Value::Function)
            };
            let info = active_fn.and_then(|f| shared.with_vm_ref(|vm| vm.debug_info_of(f)));
            (what_bytes, info, active_fn.is_none())
        } else if ci > 0 {
            let info = shared.with_vm_ref(|vm| vm.debug_info_at((ci - 1) as usize));
            (what_bytes, info, false)
        } else {
            return 0;
        }
    };

    let (what, source, short_src, linedefined, lastlinedefined, currentline, nups, func) =
        match &info {
            Some(info) => (
                info.what,
                info.source.as_str(),
                info.short_src.as_str(),
                info.linedefined,
                info.lastlinedefined,
                info.currentline,
                info.nups,
                info.func,
            ),
            None if anonymous_native => ("C", "=[C]", "[C]", -1, -1, -1, 0, None),
            None => return 0,
        };

    // C closures reserve internal slot 0 for their environment table.
    let nups = match func {
        Some(Value::Function(fid)) if shared.is_c_closure(fid) => nups.saturating_sub(1),
        _ => nups,
    };

    let mut status: c_int = 1;
    let mut push_func = false;
    let mut push_lines = false;

    for &b in opts {
        match b {
            b'S' => {
                let what_c: &'static [u8] = match what {
                    "main" => b"main\0",
                    "Lua" => b"Lua\0",
                    _ => b"C\0",
                };
                let src_ptr = shared.cache_debug_cstr(source.as_bytes());
                // SAFETY: `ar` was checked non-null; `short_src` is a fixed `[c_char; LUA_IDSIZE]`.
                unsafe {
                    (*ar).what = what_c.as_ptr().cast::<c_char>();
                    (*ar).source = src_ptr;
                    (*ar).linedefined = linedefined;
                    (*ar).lastlinedefined = lastlinedefined;
                    let dst = &mut (*ar).short_src;
                    dst.fill(0);
                    let src_bytes = short_src.as_bytes();
                    let copy_len = src_bytes.len().min(LUA_IDSIZE - 1);
                    for i in 0..copy_len {
                        dst[i] = src_bytes[i] as c_char;
                    }
                }
            }
            b'l' => {
                // SAFETY: `ar` was checked non-null.
                unsafe { (*ar).currentline = currentline };
            }
            b'u' => {
                // SAFETY: `ar` was checked non-null.
                unsafe { (*ar).nups = nups as c_int };
            }
            b'n' => {
                // SAFETY: `ar` was checked non-null.
                unsafe {
                    (*ar).name = core::ptr::null();
                    (*ar).namewhat = c"".as_ptr();
                }
            }
            b'f' => push_func = true,
            b'L' => push_lines = true,
            _ => status = 0,
        }
    }

    if push_func {
        let f = func.unwrap_or(Value::Nil);
        if let Err(err) = shared.push_value(tid, f) {
            raise_vm_error(L, err);
        }
    }
    if push_lines && let Err(err) = shared.push_value(tid, Value::Nil) {
        raise_vm_error(L, err);
    }
    status
}

/// Pushes 1-based upvalue `n` of the function at `funcindex` and returns its NUL-terminated name (or null if out
/// of range).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on memory/limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_getupvalue(
    L: *mut lua_State,
    funcindex: c_int,
    n: c_int,
) -> *const c_char {
    if n <= 0 {
        return core::ptr::null();
    }
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return core::ptr::null();
    };
    let tid = thread_id_of(st, shared);
    let Some(func @ Value::Function(fid)) = shared.get_index(tid, funcindex) else {
        return core::ptr::null();
    };
    let is_c = shared.is_c_closure(fid);
    // C closures store `env` at internal upvalue 0 and C upvalues at `1..=nup`.
    let internal_idx = if is_c { n as usize } else { (n - 1) as usize };
    let Some((name, val)) = shared.with_vm_ref(|vm| vm.get_upvalue(func, internal_idx)) else {
        return core::ptr::null();
    };
    if let Err(err) = shared.push_value(tid, val) {
        raise_vm_error(L, err);
    }
    if is_c || name.is_empty() {
        c"".as_ptr()
    } else {
        shared.cache_frame_cstr(tid, name.as_bytes())
    }
}

/// Pops a value from the stack, assigns it to 1-based upvalue `n` of the function at `funcindex`, and returns
/// its NUL-terminated name (or null if out of range).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn lua_setupvalue(
    L: *mut lua_State,
    funcindex: c_int,
    n: c_int,
) -> *const c_char {
    if n <= 0 {
        return core::ptr::null();
    }
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return core::ptr::null();
    };
    let tid = thread_id_of(st, shared);
    let Some(func @ Value::Function(fid)) = shared.get_index(tid, funcindex) else {
        return core::ptr::null();
    };
    let is_c = shared.is_c_closure(fid);
    let internal_idx = if is_c { n as usize } else { (n - 1) as usize };
    let num = shared.with_vm_ref(|vm| vm.num_upvalues(func));
    if internal_idx >= num {
        return core::ptr::null();
    }
    let val = shared.pop_value(tid).unwrap_or(Value::Nil);
    let name = match shared.with_vm_host(|vm| vm.set_upvalue(func, internal_idx, val)) {
        Ok(Some(name)) => name,
        Ok(None) => return core::ptr::null(),
        Err(err) => raise_vm_error(L, err),
    };
    if is_c || name.is_empty() {
        c"".as_ptr()
    } else {
        shared.cache_frame_cstr(tid, name.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::identity_to_u32;

    #[test]
    fn identity_to_u32_is_nonzero_and_distinct_for_globals_tables_and_functions() {
        // `_G` has tag=2 (Table), gen=1, index=0 -> 0x2000_0001_0000_0000 (low 32 bits are 0!).
        let globals_id = (2u64 << 60) ^ (1u64 << 32);
        let table1_id = (2u64 << 60) ^ ((1u64 << 32) | 1);
        let table0_gen2_id = (2u64 << 60) ^ (2u64 << 32);
        let func0_id = (3u64 << 60) ^ (1u64 << 32);
        let func1_id = (3u64 << 60) ^ ((1u64 << 32) | 1);

        let g = identity_to_u32(globals_id);
        let t1 = identity_to_u32(table1_id);
        let t0g2 = identity_to_u32(table0_gen2_id);
        let f0 = identity_to_u32(func0_id);
        let f1 = identity_to_u32(func1_id);

        assert_ne!(g, 0, "_G must never truncate to NULL on 32-bit targets");
        assert_ne!(g, t1);
        assert_ne!(g, t0g2);
        assert_ne!(g, f0);
        assert_ne!(f0, 0);
        assert_ne!(f0, f1);
        assert_ne!(identity_to_u32(0), 0);
    }
}
