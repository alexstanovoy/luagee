//! Lua 5.1 auxiliary library (`luaL_*`) and sandboxed standard library openers (`luaopen_*`).

use core::ffi::{c_char, c_int};
use std::io::Read;

use luagee::{Limit, Value, Vm};

use crate::api::{
    load_source_bytes, lua_State, lua_call, lua_checkstack, lua_concat, lua_createtable, lua_error,
    lua_getfield, lua_getmetatable, lua_gettop, lua_insert, lua_isnumber, lua_objlen,
    lua_pushcclosure, lua_pushinteger, lua_pushlstring, lua_pushstring, lua_pushvalue,
    lua_rawequal, lua_rawget, lua_rawgeti, lua_rawseti, lua_remove, lua_setfield, lua_settable,
    lua_settop, lua_tointeger, lua_tolstring, lua_tonumber, lua_touserdata, lua_type, lua_typename,
};
use crate::state::{
    DEFAULT_KEYS, MAX_C_UPVALUES, create_state, cstr_bytes, default_limits, raise_vm_error,
    state_ref, thread_id_of,
};
use crate::types::{
    LUA_ERRFILE, LUA_ERRMEM, LUA_GLOBALSINDEX, LUA_NOREF, LUA_REFNIL, LUA_REGISTRYINDEX, LUA_TNIL,
    LUA_TNONE, LUA_TTABLE, LUA_TUSERDATA, LUAL_BUFFERSIZE, lua_Integer, lua_Number, luaL_Buffer,
    luaL_Reg,
};

const FREELIST_REF: c_int = 0;

/// Converts a relative negative stack index to an absolute positive index, leaving positive indices
/// and pseudo-indices (`<= LUA_REGISTRYINDEX`) unchanged. Out-of-range negative indices and `0`
/// return `0` (`LUA_TNONE` / invalid index) so they can never alias live stack slots.
#[inline]
unsafe fn abs_index(L: *mut lua_State, idx: c_int) -> c_int {
    if idx > 0 || idx <= LUA_REGISTRYINDEX {
        idx
    } else if idx < 0 {
        // SAFETY: Caller passes a valid `lua_State *`.
        let top = unsafe { lua_gettop(L) };
        let offset = idx.unsigned_abs();
        if top >= 0 && offset <= (top as u32) {
            (top as u32 - offset + 1) as c_int
        } else {
            0
        }
    } else {
        0
    }
}

#[inline]
unsafe fn lua_pop(L: *mut lua_State, n: c_int) {
    // SAFETY: Standard Lua 5.1 `lua_pop` macro expansion.
    unsafe { lua_settop(L, -n - 1) };
}

// ---------------------------------------------------------------------------
// State creation & standard libraries
// ---------------------------------------------------------------------------

/// Creates a new Lua state with [`luagee::Limits::DEFAULT`], [`luagee::MathMode::Deterministic`],
/// and deterministic default keys. Returns null on allocation failure.
///
/// # Safety
///
/// The returned `lua_State *`, if non-null, must eventually be destroyed once via [`crate::lua_close`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luaL_newstate() -> *mut lua_State {
    create_state(default_limits(), DEFAULT_KEYS, None, core::ptr::null_mut())
}

/// Opens the sandboxed `base` and `coroutine` libraries, pushing `_G` and `coroutine` onto the stack (returns `2`).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on allocation or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaopen_base(L: *mut lua_State) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let (globals, corout) = match shared.with_vm_host(|vm| {
        let g = vm.open_base()?;
        let co = vm.open_coroutine()?;
        Ok((g, co))
    }) {
        Ok(pair) => pair,
        Err(err) => raise_vm_error(L, err),
    };
    if let Err(err) = shared.push_value(tid, Value::Table(globals)) {
        raise_vm_error(L, err);
    }
    if let Err(err) = shared.push_value(tid, Value::Table(corout)) {
        raise_vm_error(L, err);
    }
    2
}

/// Opens the sandboxed `package` library (`require`, `module`, `package.loaded`), pushing `package` onto the stack (returns `1`).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on allocation or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaopen_package(L: *mut lua_State) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let tbl = match shared.with_vm_host(|vm| {
        let pkg = vm.open_package()?;
        if let Value::Table(pkg_loaded) = vm.raw_get_field(pkg, b"loaded")? {
            // If `luaL_register` / `luaL_openlib` created a `_LOADED` table before `luaopen_package`,
            // migrate its entries into `package.loaded` before aliasing `registry["_LOADED"]` directly.
            if let Value::Table(prev_loaded) = vm.raw_get_field(shared.registry, b"_LOADED")?
                && prev_loaded != pkg_loaded
            {
                let mut k = Value::Nil;
                while let Some((nk, nv)) = vm.raw_next(prev_loaded, k)? {
                    if matches!(vm.raw_get(pkg_loaded, nk)?, Value::Nil) {
                        vm.raw_set(pkg_loaded, nk, nv)?;
                    }
                    k = nk;
                }
            }
            vm.raw_set_field(shared.registry, b"_LOADED", Value::Table(pkg_loaded))?;
        }
        Ok(pkg)
    }) {
        Ok(t) => t,
        Err(err) => raise_vm_error(L, err),
    };
    if let Err(err) = shared.push_value(tid, Value::Table(tbl)) {
        raise_vm_error(L, err);
    }
    1
}

/// Opens the `table` standard library, pushing `table` onto the stack (returns `1`).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on allocation or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaopen_table(L: *mut lua_State) -> c_int {
    open_single_lib(L, Vm::open_table)
}

/// Opens the `string` standard library (and string metatable), pushing `string` onto the stack (returns `1`).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on allocation or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaopen_string(L: *mut lua_State) -> c_int {
    open_single_lib(L, Vm::open_string)
}

/// Opens the `math` standard library, pushing `math` onto the stack (returns `1`).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on allocation or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaopen_math(L: *mut lua_State) -> c_int {
    open_single_lib(L, Vm::open_math)
}

/// Opens the sandboxed `debug` library (`traceback`, `getinfo`), pushing `debug` onto the stack (returns `1`).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on allocation or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaopen_debug(L: *mut lua_State) -> c_int {
    open_single_lib(L, Vm::open_debug)
}

/// Opens the LuaJIT `bit` library, pushing `bit` onto the stack (returns `1`).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on allocation or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaopen_bit(L: *mut lua_State) -> c_int {
    open_single_lib(L, Vm::open_bit)
}

/// Opens the Lua 5.3 `utf8` standard library, pushing `utf8` onto the stack (returns `1`).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on allocation or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaopen_utf8(L: *mut lua_State) -> c_int {
    open_single_lib(L, Vm::open_utf8)
}

fn open_single_lib(
    L: *mut lua_State,
    opener: fn(&mut Vm) -> Result<luagee::TableId, luagee::LuaError>,
) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    let tid = thread_id_of(st, shared);
    let tbl = match shared.with_vm_host(opener) {
        Ok(t) => t,
        Err(err) => raise_vm_error(L, err),
    };
    if let Err(err) = shared.push_value(tid, Value::Table(tbl)) {
        raise_vm_error(L, err);
    }
    1
}

/// Opens all sandboxed standard libraries (`base`, `coroutine`, `package`, `table`, `string`, `math`, `debug`,
/// `bit`, `utf8`) without `io` or `os`, restoring stack height.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on allocation or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_openlibs(L: *mut lua_State) {
    // SAFETY: Opens all sandboxed luagee standard libraries (no io/os) and restores stack height.
    unsafe {
        if state_ref(L).is_none() {
            return;
        }
        let top = lua_gettop(L);
        let _ = luaopen_base(L);
        let _ = luaopen_package(L);
        let _ = luaopen_table(L);
        let _ = luaopen_string(L);
        let _ = luaopen_math(L);
        let _ = luaopen_debug(L);
        let _ = luaopen_bit(L);
        let _ = luaopen_utf8(L);
        lua_settop(L, top);
    }
}

// ---------------------------------------------------------------------------
// Error reporting & location
// ---------------------------------------------------------------------------

/// Pushes a string identifying the current position of the control at call-stack level `lvl`.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. May unwind via `extern "C-unwind"` on allocation or limit error.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_where(L: *mut lua_State, lvl: c_int) {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    let tid = thread_id_of(st, shared);
    let prefix = shared.with_vm_ref(|vm| vm.where_prefix(i64::from(lvl)));
    let val = match shared.with_vm_host(|vm| vm.new_string(&prefix)) {
        Ok(v) => v,
        Err(err) => raise_vm_error(L, err),
    };
    if let Err(err) = shared.push_value(tid, val) {
        raise_vm_error(L, err);
    }
}

/// Raises a located Lua error with the plain NUL-terminated message `msg` (never returns).
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer. If `msg` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luagee_laux_error_str(
    L: *mut lua_State,
    msg: *const c_char,
) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` and NUL-terminated `msg` (or null).
    unsafe {
        luaL_where(L, 1);
        if msg.is_null() {
            lua_pushlstring(L, b"".as_ptr().cast::<c_char>(), 0);
        } else {
            lua_pushstring(L, msg);
        }
        lua_concat(L, 2);
        lua_error(L)
    }
}

/// Raises a `"bad argument #<numarg> (<extramsg>)"` error via `extern "C-unwind"` (never returns).
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer. If `extramsg` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_argerror(
    L: *mut lua_State,
    numarg: c_int,
    extramsg: *const c_char,
) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` and optional NUL-terminated `extramsg`.
    let extra = unsafe { cstr_bytes(extramsg) }
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();
    let msg = format!("bad argument #{numarg} ({extra})\0");
    // SAFETY: `msg` is NUL-terminated and lives across the error call.
    unsafe { luagee_laux_error_str(L, msg.as_ptr().cast::<c_char>()) }
}

/// Raises a type-mismatch argument error naming expected type `tname` via `extern "C-unwind"` (never returns).
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer. If `tname` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_typerror(
    L: *mut lua_State,
    narg: c_int,
    tname: *const c_char,
) -> c_int {
    // SAFETY: Caller passes a valid `lua_State *` and NUL-terminated `tname`.
    let expected = unsafe { cstr_bytes(tname) }
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_else(|| "value".to_owned());
    let actual_ptr = unsafe { lua_typename(L, lua_type(L, narg)) };
    let actual = unsafe { cstr_bytes(actual_ptr) }
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_else(|| "no value".to_owned());
    let msg = format!("{expected} expected, got {actual}\0");
    // SAFETY: `msg` is NUL-terminated.
    unsafe { luaL_argerror(L, narg, msg.as_ptr().cast::<c_char>()) }
}

// ---------------------------------------------------------------------------
// Argument checking helpers
// ---------------------------------------------------------------------------

/// Grows the stack to hold at least `sz` more elements, raising a stack overflow error (with optional `msg`) on failure.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer. If `msg` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_checkstack(L: *mut lua_State, sz: c_int, msg: *const c_char) {
    // SAFETY: Caller passes a valid `lua_State *` and optional NUL-terminated `msg`.
    if unsafe { lua_checkstack(L, sz) } == 0 {
        let extra = unsafe { cstr_bytes(msg) }.map(|b| String::from_utf8_lossy(b).into_owned());
        let text = match extra {
            Some(m) => format!("stack overflow ({m})\0"),
            None => "stack overflow\0".to_owned(),
        };
        unsafe { luagee_laux_error_str(L, text.as_ptr().cast::<c_char>()) };
    }
}

/// Checks that argument `narg` has Lua type tag `t`, raising [`luaL_typerror`] otherwise.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_checktype(L: *mut lua_State, narg: c_int, t: c_int) {
    // SAFETY: Caller passes a valid `lua_State *`.
    unsafe {
        if lua_type(L, narg) != t {
            luaL_typerror(L, narg, lua_typename(L, t));
        }
    }
}

/// Checks that argument `narg` exists (including `nil`), raising [`luaL_argerror`] if absent.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_checkany(L: *mut lua_State, narg: c_int) {
    // SAFETY: Caller passes a valid `lua_State *`.
    unsafe {
        if lua_type(L, narg) == LUA_TNONE {
            luaL_argerror(L, narg, c"value expected".as_ptr());
        }
    }
}

/// Checks that argument `numArg` is a string (or number converted to string), optionally writing its byte length to `l`.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer. If `l` is non-null, it must be valid for writes of `usize`.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_checklstring(
    L: *mut lua_State,
    numArg: c_int,
    l: *mut usize,
) -> *const c_char {
    // SAFETY: Caller passes a valid `lua_State *` and optional writable `l`.
    unsafe {
        let s = lua_tolstring(L, numArg, l);
        if s.is_null() {
            luaL_typerror(L, numArg, c"string".as_ptr());
        }
        s
    }
}

/// Returns argument `numArg` as a string, or `def` if the argument is absent or `nil`.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer. If `def` is non-null, it must be a valid NUL-terminated C string.
/// If `l` is non-null, it must be valid for writes of `usize`.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_optlstring(
    L: *mut lua_State,
    numArg: c_int,
    def: *const c_char,
    l: *mut usize,
) -> *const c_char {
    // SAFETY: Caller passes a valid `lua_State *`, optional NUL-terminated `def`, and optional writable `l`.
    unsafe {
        let tp = lua_type(L, numArg);
        if tp == LUA_TNONE || tp == LUA_TNIL {
            if !l.is_null() {
                *l = cstr_bytes(def).map_or(0, <[u8]>::len);
            }
            def
        } else {
            luaL_checklstring(L, numArg, l)
        }
    }
}

/// Checks that argument `numArg` is a number (or numeric string) and returns it.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_checknumber(L: *mut lua_State, numArg: c_int) -> lua_Number {
    // SAFETY: Caller passes a valid `lua_State *`.
    unsafe {
        let d = lua_tonumber(L, numArg);
        if d == 0.0 && lua_isnumber(L, numArg) == 0 {
            luaL_typerror(L, numArg, c"number".as_ptr());
        }
        d
    }
}

/// Returns argument `nArg` as a number, or `def` if absent or `nil`.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_optnumber(
    L: *mut lua_State,
    nArg: c_int,
    def: lua_Number,
) -> lua_Number {
    // SAFETY: Caller passes a valid `lua_State *`.
    unsafe {
        let tp = lua_type(L, nArg);
        if tp == LUA_TNONE || tp == LUA_TNIL {
            def
        } else {
            luaL_checknumber(L, nArg)
        }
    }
}

/// Checks that argument `numArg` is a number and returns it truncated to `lua_Integer`.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_checkinteger(L: *mut lua_State, numArg: c_int) -> lua_Integer {
    // SAFETY: Caller passes a valid `lua_State *`.
    unsafe {
        let d = lua_tointeger(L, numArg);
        if d == 0 && lua_isnumber(L, numArg) == 0 {
            luaL_typerror(L, numArg, c"number".as_ptr());
        }
        d
    }
}

/// Returns argument `nArg` as a `lua_Integer`, or `def` if absent or `nil`.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_optinteger(
    L: *mut lua_State,
    nArg: c_int,
    def: lua_Integer,
) -> lua_Integer {
    // SAFETY: Caller passes a valid `lua_State *`.
    unsafe {
        let tp = lua_type(L, nArg);
        if tp == LUA_TNONE || tp == LUA_TNIL {
            def
        } else {
            luaL_checkinteger(L, nArg)
        }
    }
}

/// Checks that string argument `narg` (or default `def`) matches an entry in the null-terminated array `lst`
/// and returns its 0-based index, raising [`luaL_argerror`] if not found.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer. If `def` is non-null, it must be a valid NUL-terminated C string.
/// If `lst` is non-null, it must point to a NULL-terminated array of valid NUL-terminated C string pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_checkoption(
    L: *mut lua_State,
    narg: c_int,
    def: *const c_char,
    lst: *const *const c_char,
) -> c_int {
    // SAFETY: Caller passes valid `L`, optional NUL-terminated `def`, and NULL-terminated array `lst`.
    let name_ptr = unsafe {
        if def.is_null() {
            luaL_checklstring(L, narg, core::ptr::null_mut())
        } else {
            luaL_optlstring(L, narg, def, core::ptr::null_mut())
        }
    };
    let name_bytes = unsafe { cstr_bytes(name_ptr) }.unwrap_or(b"");
    if !lst.is_null() {
        let mut i: isize = 0;
        loop {
            // SAFETY: Caller guarantees `lst` is a NULL-terminated array of C string pointers.
            let entry = unsafe { *lst.offset(i) };
            if entry.is_null() {
                break;
            }
            if unsafe { cstr_bytes(entry) } == Some(name_bytes) {
                return i as c_int;
            }
            i += 1;
        }
    }
    let name_str = String::from_utf8_lossy(name_bytes);
    let msg = format!("invalid option '{name_str}'\0");
    // SAFETY: `msg` is NUL-terminated.
    unsafe { luaL_argerror(L, narg, msg.as_ptr().cast::<c_char>()) }
}

// ---------------------------------------------------------------------------
// Metatables & userdata typing
// ---------------------------------------------------------------------------

/// Creates a new metatable in the registry under key `tname` if absent (returning `1`), or pushes the existing
/// value (returning `0`).
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer. If `tname` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_newmetatable(
    L: *mut lua_State,
    tname: *const c_char,
) -> c_int {
    if tname.is_null() {
        return 0;
    }
    // SAFETY: Caller passes valid `L` and NUL-terminated `tname`.
    unsafe {
        lua_getfield(L, LUA_REGISTRYINDEX, tname);
        if lua_type(L, -1) != LUA_TNIL {
            return 0;
        }
        lua_pop(L, 1);
        lua_createtable(L, 0, 0);
        lua_pushvalue(L, -1);
        lua_setfield(L, LUA_REGISTRYINDEX, tname);
        1
    }
}

/// Checks that argument `ud` is full userdata with registry metatable `tname` and returns its data pointer,
/// raising [`luaL_typerror`] otherwise.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer. If `tname` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_checkudata(
    L: *mut lua_State,
    ud: c_int,
    tname: *const c_char,
) -> *mut core::ffi::c_void {
    // SAFETY: Caller passes valid `L` and NUL-terminated `tname`.
    unsafe {
        if !tname.is_null() && lua_type(L, ud) == LUA_TUSERDATA {
            let p = lua_touserdata(L, ud);
            if !p.is_null() && lua_getmetatable(L, ud) != 0 {
                lua_getfield(L, LUA_REGISTRYINDEX, tname);
                let eq = lua_rawequal(L, -1, -2);
                lua_pop(L, 2);
                if eq != 0 {
                    return p;
                }
            }
        }
        luaL_typerror(L, ud, tname);
        core::ptr::null_mut()
    }
}

/// Pushes field `e` from the metatable of the object at `obj` (returning `1`), or returns `0` if absent.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer. If `e` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_getmetafield(
    L: *mut lua_State,
    obj: c_int,
    e: *const c_char,
) -> c_int {
    if e.is_null() {
        return 0;
    }
    // SAFETY: Caller passes valid `L` and NUL-terminated field name `e`.
    unsafe {
        if lua_getmetatable(L, obj) == 0 {
            return 0;
        }
        lua_pushstring(L, e);
        lua_rawget(L, -2);
        if lua_type(L, -1) == LUA_TNIL {
            lua_pop(L, 2);
            0
        } else {
            lua_remove(L, -2);
            1
        }
    }
}

/// Calls metamethod `e` on the object at `obj`, pushing its single result (returning `1`), or returns `0` if absent.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer. If `e` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_callmeta(
    L: *mut lua_State,
    obj: c_int,
    e: *const c_char,
) -> c_int {
    // SAFETY: Caller passes valid `L` and NUL-terminated `e`.
    unsafe {
        let obj = abs_index(L, obj);
        if luaL_getmetafield(L, obj, e) == 0 {
            return 0;
        }
        lua_pushvalue(L, obj);
        lua_call(L, 1, 1);
        1
    }
}

// ---------------------------------------------------------------------------
// Reference system (`luaL_ref` / `luaL_unref`)
// ---------------------------------------------------------------------------

/// Creates and returns a unique integer reference in table `t` for the popped top stack value
/// (or [`LUA_REFNIL`] for `nil`).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_ref(L: *mut lua_State, t: c_int) -> c_int {
    // SAFETY: Caller passes valid `L` and table index `t`.
    unsafe {
        if state_ref(L).is_none() {
            return LUA_REFNIL;
        }
        let t = abs_index(L, t);
        let top_type = lua_type(L, -1);
        if top_type == LUA_TNONE {
            return LUA_REFNIL;
        }
        if t == 0 {
            lua_pop(L, 1);
            return LUA_NOREF;
        }
        if top_type == LUA_TNIL {
            lua_pop(L, 1);
            return LUA_REFNIL;
        }
        lua_rawgeti(L, t, FREELIST_REF);
        let mut r = lua_tointeger(L, -1) as c_int;
        lua_pop(L, 1);
        if r != 0 {
            lua_rawgeti(L, t, r);
            lua_rawseti(L, t, FREELIST_REF);
        } else {
            r = lua_objlen(L, t) as c_int + 1;
        }
        lua_rawseti(L, t, r);
        r
    }
}

/// Releases reference `r` from table `t` so the referenced value can be collected and `r` may be reused.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_unref(L: *mut lua_State, t: c_int, r: c_int) {
    // `FREELIST_REF` is 0, `LUA_REFNIL` is -1, `LUA_NOREF` is -2; valid refs are strictly positive.
    if r <= 0 {
        return;
    }
    // SAFETY: Caller passes valid `L` and table index `t`.
    unsafe {
        if state_ref(L).is_none() {
            return;
        }
        let t = abs_index(L, t);
        if t == 0 {
            return;
        }
        lua_rawgeti(L, t, FREELIST_REF);
        lua_rawseti(L, t, r);
        lua_pushinteger(L, r as lua_Integer);
        lua_rawseti(L, t, FREELIST_REF);
    }
}

// ---------------------------------------------------------------------------
// Module registration (`luaL_register` / `luaL_openlib` / `luaL_findtable`)
// ---------------------------------------------------------------------------

/// Walks or creates nested tables named by dotted path `fname` starting at table `idx`, pushing the final table
/// and returning null on success or a pointer into `fname` at the conflicting non-table field.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer. If `fname` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_findtable(
    L: *mut lua_State,
    idx: c_int,
    fname: *const c_char,
    szhint: c_int,
) -> *const c_char {
    if fname.is_null() {
        return core::ptr::null();
    }
    // Copy `fname` into an owned buffer BEFORE invoking any Lua API functions so passing a pointer
    // derived from `lua_tostring(L, ...)` never holds a live borrow across mutating Lua calls.
    // SAFETY: Caller passes valid `L` and NUL-terminated dotted path `fname`.
    let owned = unsafe { cstr_bytes(fname) }.unwrap_or(b"").to_vec();
    unsafe { lua_pushvalue(L, idx) };

    let mut pos: usize = 0;
    loop {
        let rem = &owned[pos..];
        let dot = rem.iter().position(|&b| b == b'.');
        let seg_len = dot.unwrap_or(rem.len());
        let seg = &rem[..seg_len];

        // SAFETY: `seg` points to owned bytes of length `seg_len`; `fname.add(pos)` points into the
        // caller's `fname` buffer at the conflicting segment per Lua 5.1's `luaL_findtable` contract.
        unsafe {
            lua_pushlstring(L, seg.as_ptr().cast::<c_char>(), seg_len);
            lua_rawget(L, -2);
            let tp = lua_type(L, -1);
            if tp == LUA_TNIL {
                lua_pop(L, 1);
                lua_createtable(L, 0, if dot.is_some() { 1 } else { szhint });
                lua_pushlstring(L, seg.as_ptr().cast::<c_char>(), seg_len);
                lua_pushvalue(L, -2);
                lua_settable(L, -4);
            } else if tp != LUA_TTABLE {
                lua_pop(L, 2);
                return fname.add(pos);
            }
            lua_remove(L, -2);
        }

        match dot {
            Some(d) => pos += d + 1,
            None => return core::ptr::null(),
        }
    }
}

/// Registers functions from null-terminated array `l` (each closed over `nup` upvalues on the stack) into
/// module `libname` (or the table below the upvalues when `libname` is null).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `libname` is non-null, it must be a valid NUL-terminated
/// C string. If `l` is non-null, it must point to a sentinel-terminated (`name == NULL`) array of `luaL_Reg`.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_openlib(
    L: *mut lua_State,
    libname: *const c_char,
    l: *const luaL_Reg,
    nup: c_int,
) {
    // SAFETY: Caller passes valid `L`, optional `libname`, and NULL-terminated `luaL_Reg` array `l`.
    unsafe {
        if state_ref(L).is_none() {
            return;
        }
        let nup = nup.max(0);
        if nup > MAX_C_UPVALUES {
            luagee_laux_error_str(L, c"too many upvalues".as_ptr());
        }
        if !libname.is_null() {
            // Copy `libname` into a local NUL-terminated buffer before invoking mutating Lua calls
            // so callers passing `lua_tostring(L, ...)` never alias across stack/GC mutations.
            let mut owned_name = cstr_bytes(libname).unwrap_or(b"").to_vec();
            owned_name.push(0);
            let libname_ptr = owned_name.as_ptr().cast::<c_char>();
            let mut size: c_int = 0;
            if !l.is_null() {
                let mut p = l;
                while !(*p).name.is_null() {
                    size += 1;
                    p = p.add(1);
                }
            }
            luaL_findtable(L, LUA_REGISTRYINDEX, c"_LOADED".as_ptr(), 1);
            lua_getfield(L, -1, libname_ptr);
            if lua_type(L, -1) != LUA_TTABLE {
                lua_pop(L, 1);
                if !luaL_findtable(L, LUA_GLOBALSINDEX, libname_ptr, size).is_null() {
                    let name = String::from_utf8_lossy(&owned_name[..owned_name.len() - 1]);
                    let msg = format!("name conflict for module '{name}'\0");
                    luagee_laux_error_str(L, msg.as_ptr().cast::<c_char>());
                }
                lua_pushvalue(L, -1);
                lua_setfield(L, -3, libname_ptr);
            }
            lua_remove(L, -2);
            lua_insert(L, -(nup + 1));
        }

        // Compute the absolute stack index of the target table BEFORE pushing upvalues so
        // `lua_setfield` can never collide with pseudo-indices (`LUA_GLOBALSINDEX`, etc.).
        let tbl_idx = abs_index(L, -(nup + 1));
        luaL_checkstack(L, nup, c"too many upvalues".as_ptr());
        if !l.is_null() {
            let mut p = l;
            while !(*p).name.is_null() {
                for _ in 0..nup {
                    lua_pushvalue(L, -nup);
                }
                lua_pushcclosure(L, (*p).func, nup);
                lua_setfield(L, tbl_idx, (*p).name);
                p = p.add(1);
            }
        }
        lua_pop(L, nup);
    }
}

/// Opens a library by calling [`luaL_openlib`] with `0` upvalues.
///
/// # Safety
///
/// Same safety requirements as [`luaL_openlib`].
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_register(
    L: *mut lua_State,
    libname: *const c_char,
    l: *const luaL_Reg,
) {
    // SAFETY: Delegates directly to `luaL_openlib` with 0 upvalues.
    unsafe { luaL_openlib(L, libname, l, 0) };
}

// ---------------------------------------------------------------------------
// Source loaders (`luaL_loadbuffer` / `luaL_loadstring` / `luaL_loadfile`)
// ---------------------------------------------------------------------------

/// Compiles Lua source bytes (`buff`, `sz`) as a chunk named `name`, pushing the compiled function or an error
/// message. Binary bytecode chunks are rejected with [`crate::LUA_ERRSYNTAX`].
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `sz > 0` and `buff` is non-null, `buff` must point to
/// at least `sz` readable bytes. If `name` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luaL_loadbuffer(
    L: *mut lua_State,
    buff: *const c_char,
    sz: usize,
    name: *const c_char,
) -> c_int {
    // SAFETY: Caller passes valid `L`, buffer `buff` of `sz` bytes, and optional NUL-terminated `name`.
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return LUA_ERRMEM;
    };
    let tid = thread_id_of(st, shared);
    let max_size = shared.with_vm_ref(|vm| vm.limits().module_size);
    let source: &[u8] = if sz == 0 || buff.is_null() {
        b""
    } else {
        if sz > isize::MAX as usize || sz > max_size {
            shared.push_limit_message(tid, Limit::ModuleSize);
            return LUA_ERRMEM;
        }
        // SAFETY: Checked `sz <= isize::MAX`, `sz > 0`, `!buff.is_null()`;
        // caller guarantees `buff` points to at least `sz` readable bytes.
        unsafe { core::slice::from_raw_parts(buff.cast::<u8>(), sz) }
    };
    let chunk_name = unsafe { cstr_bytes(name) }
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_else(|| String::from_utf8_lossy(source).into_owned());
    load_source_bytes(tid, shared, &chunk_name, source)
}

/// Compiles a NUL-terminated Lua source string `s` as a chunk via [`luaL_loadbuffer`].
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `s` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luaL_loadstring(L: *mut lua_State, s: *const c_char) -> c_int {
    if s.is_null() {
        // SAFETY: Loads empty buffer cleanly.
        return unsafe { luaL_loadbuffer(L, b"".as_ptr().cast::<c_char>(), 0, s) };
    }
    // SAFETY: Caller guarantees non-null `s` is a valid NUL-terminated C string.
    let bytes = unsafe { cstr_bytes(s) }.unwrap_or(b"");
    // SAFETY: `bytes` comes directly from `s`.
    unsafe { luaL_loadbuffer(L, s, bytes.len(), s) }
}

/// Host-side helper that reads a Lua source file at `filename` (bounded by `Limits::module_size`, stripping a
/// leading UTF-8 BOM and Unix `#!` line) and compiles it onto the stack.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `filename` is non-null, it must be a valid NUL-terminated
/// path string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luaL_loadfile(L: *mut lua_State, filename: *const c_char) -> c_int {
    // SAFETY: Caller passes valid `L` and NUL-terminated path `filename` (or null).
    let Some((st, shared)) = (unsafe { state_ref(L) }) else {
        return LUA_ERRFILE;
    };
    let tid = thread_id_of(st, shared);
    let Some(path_bytes) = (unsafe { cstr_bytes(filename) }) else {
        let msg = "cannot open <null>: invalid filename";
        if let Ok(v) = shared.with_vm_host(|vm| vm.new_string(msg.as_bytes())) {
            let _ = shared.push_value(tid, v);
        }
        return LUA_ERRFILE;
    };
    let path_str = String::from_utf8_lossy(path_bytes);
    let max_size = shared.with_vm_ref(|vm| vm.limits().module_size);
    let file = match std::fs::File::open(path_str.as_ref()) {
        Ok(f) => f,
        Err(io_err) => {
            let msg = format!("cannot open {path_str}: {io_err}");
            if let Ok(v) = shared.with_vm_host(|vm| vm.new_string(msg.as_bytes())) {
                let _ = shared.push_value(tid, v);
            }
            return LUA_ERRFILE;
        }
    };
    let mut contents = Vec::new();
    // Cap host file read to `module_size + 1` bytes (plus 3-byte BOM headroom) so huge files / special devices
    // cannot bypass `Limits::module_size` and OOM the process.
    let read_cap = (max_size as u64).saturating_add(4);
    if let Err(io_err) = file.take(read_cap).read_to_end(&mut contents) {
        let msg = format!("cannot read {path_str}: {io_err}");
        if let Ok(v) = shared.with_vm_host(|vm| vm.new_string(msg.as_bytes())) {
            let _ = shared.push_value(tid, v);
        }
        return LUA_ERRFILE;
    }
    // Lua 5.1 skips a leading UTF-8 BOM and Unix `#!` first line in `luaL_loadfile`.
    if contents.starts_with(&[0xEF, 0xBB, 0xBF]) {
        contents.drain(..3);
    }
    if contents.len() > max_size {
        shared.push_limit_message(tid, Limit::ModuleSize);
        return LUA_ERRMEM;
    }
    if contents.starts_with(b"#") {
        if let Some(nl) = contents.iter().position(|&b| b == b'\n') {
            // Keep the newline so line numbers match the file.
            contents.drain(..nl);
        } else {
            contents.clear();
        }
    }
    let chunk = format!("@{path_str}");
    load_source_bytes(tid, shared, &chunk, &contents)
}

// ---------------------------------------------------------------------------
// String substitution helper (`luaL_gsub`)
// ---------------------------------------------------------------------------

/// Replaces every literal occurrence of `p` in `s` with `r`, pushes the resulting string onto `L`'s stack,
/// and returns a NUL-terminated pointer to it.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. Any non-null `s`, `p`, or `r` must be a valid
/// NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_gsub(
    L: *mut lua_State,
    s: *const c_char,
    p: *const c_char,
    r: *const c_char,
) -> *const c_char {
    // SAFETY: Caller passes valid `L` and NUL-terminated strings `s`, `p`, `r`.
    let Some((_, shared)) = (unsafe { state_ref(L) }) else {
        return core::ptr::null();
    };
    let max_str = shared.with_vm_ref(|vm| vm.limits().string_length);
    let sb = unsafe { cstr_bytes(s) }.unwrap_or(b"");
    let pb = unsafe { cstr_bytes(p) }.unwrap_or(b"");
    let rb = unsafe { cstr_bytes(r) }.unwrap_or(b"");
    let mut out = Vec::with_capacity(sb.len().min(max_str));
    if pb.is_empty() {
        if sb.len() > max_str {
            let err = shared
                .with_vm_host(|vm| Err::<(), _>(vm.error("string length overflow")))
                .unwrap_err();
            raise_vm_error(L, err);
        }
        out.extend_from_slice(sb);
    } else {
        let mut i = 0;
        while i + pb.len() <= sb.len() {
            if &sb[i..i + pb.len()] == pb {
                if out.len().saturating_add(rb.len()) > max_str {
                    let err = shared
                        .with_vm_host(|vm| Err::<(), _>(vm.error("string length overflow")))
                        .unwrap_err();
                    raise_vm_error(L, err);
                }
                out.extend_from_slice(rb);
                i += pb.len();
            } else {
                if out.len() >= max_str {
                    let err = shared
                        .with_vm_host(|vm| Err::<(), _>(vm.error("string length overflow")))
                        .unwrap_err();
                    raise_vm_error(L, err);
                }
                out.push(sb[i]);
                i += 1;
            }
        }
        let rem = &sb[i..];
        if out.len().saturating_add(rem.len()) > max_str {
            let err = shared
                .with_vm_host(|vm| Err::<(), _>(vm.error("string length overflow")))
                .unwrap_err();
            raise_vm_error(L, err);
        }
        out.extend_from_slice(rem);
    }
    // SAFETY: Pushes result onto `L`'s stack and returns its NUL-terminated stack pointer.
    unsafe {
        lua_pushlstring(L, out.as_ptr().cast::<c_char>(), out.len());
        lua_tolstring(L, -1, core::ptr::null_mut())
    }
}

// ---------------------------------------------------------------------------
// Generic Buffer manipulation (`luaL_Buffer`)
// ---------------------------------------------------------------------------

#[inline]
unsafe fn buffer_len(B: *const luaL_Buffer) -> usize {
    // SAFETY: Caller verified `B` is non-null and initialized via `luaL_buffinit`.
    let base = unsafe { (*B).buffer.as_ptr() as usize };
    let cur = unsafe { (*B).p as usize };
    cur.saturating_sub(base).min(LUAL_BUFFERSIZE)
}

unsafe fn empty_buffer(B: *mut luaL_Buffer) -> bool {
    // SAFETY: Caller verified `B` is non-null.
    let len = unsafe { buffer_len(B) };
    if len == 0 {
        return false;
    }
    unsafe {
        lua_pushlstring((*B).L, (*B).buffer.as_ptr(), len);
        (*B).p = (*B).buffer.as_mut_ptr();
        (*B).lvl += 1;
    }
    true
}

unsafe fn adjust_stack(B: *mut luaL_Buffer) {
    // SAFETY: Caller verified `B` is non-null; mirrors PUC Lua 5.1's `adjuststack`.
    unsafe {
        if (*B).lvl > 1 {
            let L = (*B).L;
            let mut toget = 1;
            let mut toplen = lua_objlen(L, -1);
            loop {
                let l = lua_objlen(L, -(toget + 1));
                if (*B).lvl - toget + 1 >= 10 || toplen > l {
                    toplen = toplen.saturating_add(l);
                    toget += 1;
                } else {
                    break;
                }
                if toget >= (*B).lvl {
                    break;
                }
            }
            lua_concat(L, toget);
            (*B).lvl = (*B).lvl - toget + 1;
        }
    }
}

/// Initializes a [`luaL_Buffer`] `B` bound to state `L`.
///
/// # Safety
///
/// `L` must be a valid live `lua_State` pointer. If `B` is non-null, it must point to valid writable storage for
/// `luaL_Buffer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luaL_buffinit(L: *mut lua_State, B: *mut luaL_Buffer) {
    if B.is_null() {
        return;
    }
    // SAFETY: `B` was checked non-null.
    unsafe {
        (*B).L = L;
        (*B).p = (*B).buffer.as_mut_ptr();
        (*B).lvl = 0;
    }
}

/// Flushes buffered bytes if needed and returns a writable pointer to [`LUAL_BUFFERSIZE`] bytes inside `B`.
///
/// # Safety
///
/// If `B` is non-null, it must be initialized via [`luaL_buffinit`] and bound to a live `lua_State`.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_prepbuffer(B: *mut luaL_Buffer) -> *mut c_char {
    if B.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: `B` was checked non-null.
    unsafe {
        if empty_buffer(B) {
            adjust_stack(B);
        }
        (*B).buffer.as_mut_ptr()
    }
}

/// Appends `l` bytes from `s` into buffer `B`.
///
/// # Safety
///
/// If `B` is non-null, it must be initialized via [`luaL_buffinit`] with a live `lua_State`. If `l > 0` and `s` is
/// non-null, `s` must point to at least `l` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_addlstring(B: *mut luaL_Buffer, s: *const c_char, l: usize) {
    if B.is_null() || l == 0 || s.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `B` is initialized and `s` points to `l` readable bytes.
    unsafe {
        if (*B).L.is_null() {
            return;
        }
        let used = buffer_len(B);
        let free = LUAL_BUFFERSIZE.saturating_sub(used);
        if l <= free {
            core::ptr::copy(s, (*B).p, l);
            (*B).p = (*B).p.add(l);
        } else {
            let _ = empty_buffer(B);
            lua_pushlstring((*B).L, s, l);
            (*B).lvl += 1;
            adjust_stack(B);
        }
    }
}

/// Appends NUL-terminated string `s` into buffer `B`.
///
/// # Safety
///
/// If `B` is non-null, it must be initialized via [`luaL_buffinit`]. If `s` is non-null, it must be a valid
/// NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_addstring(B: *mut luaL_Buffer, s: *const c_char) {
    if B.is_null() || s.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `s` is a valid NUL-terminated C string.
    let bytes = unsafe { cstr_bytes(s) }.unwrap_or(b"");
    // SAFETY: Delegates to `luaL_addlstring` with exact length.
    unsafe { luaL_addlstring(B, s, bytes.len()) };
}

/// Appends single byte `c` into buffer `B`.
///
/// # Safety
///
/// If `B` is non-null, it must be initialized via [`luaL_buffinit`] with a live `lua_State`.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_addchar(B: *mut luaL_Buffer, c: c_char) {
    if B.is_null() {
        return;
    }
    // SAFETY: `B` was checked non-null; flushes if buffer is full before writing 1 byte.
    unsafe {
        if buffer_len(B) >= LUAL_BUFFERSIZE {
            let _ = luaL_prepbuffer(B);
        }
        *(*B).p = c;
        (*B).p = (*B).p.add(1);
    }
}

/// Pops the top value from `B->L` (converting numbers to strings) and appends its bytes into buffer `B`.
///
/// # Safety
///
/// If `B` is non-null, it must be initialized via [`luaL_buffinit`] with a live `lua_State`.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_addvalue(B: *mut luaL_Buffer) {
    if B.is_null() {
        return;
    }
    // SAFETY: `B` was checked non-null.
    unsafe {
        let L = (*B).L;
        if L.is_null() {
            return;
        }
        let mut vl: usize = 0;
        let s = lua_tolstring(L, -1, &mut vl);
        if s.is_null() {
            return;
        }
        let free = LUAL_BUFFERSIZE.saturating_sub(buffer_len(B));
        if vl <= free {
            core::ptr::copy(s, (*B).p, vl);
            (*B).p = (*B).p.add(vl);
            lua_pop(L, 1);
        } else {
            if empty_buffer(B) {
                lua_insert(L, -2);
            }
            (*B).lvl += 1;
            adjust_stack(B);
        }
    }
}

/// Finishes building buffer `B`, leaving the concatenated final string on top of `B->L`'s stack.
///
/// # Safety
///
/// If `B` is non-null, it must be initialized via [`luaL_buffinit`] with a live `lua_State`.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaL_pushresult(B: *mut luaL_Buffer) {
    if B.is_null() {
        return;
    }
    // SAFETY: `B` was checked non-null.
    unsafe {
        let _ = empty_buffer(B);
        lua_concat((*B).L, (*B).lvl);
        (*B).lvl = 1;
    }
}
