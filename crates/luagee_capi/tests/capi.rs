//! Integration tests for `luagee_capi`: Lua 5.1 C-API coverage, reentrancy, unwinding, GC rooting,
//! userdata, coroutines, sandbox limits, and determinism.

#![allow(non_snake_case)]

use core::ffi::{CStr, c_char, c_int, c_void};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::panic::AssertUnwindSafe;
use std::ptr;

use luagee_capi::*;

/// Counts what each thread holds of the host's memory, and sees one block of it go. The C API works on its caller's
/// thread alone, so neither depends on the tests that run beside.
struct WatchingAllocator;

thread_local! {
    static HELD: Cell<isize> = const { Cell::new(0) };
    static MOST_HELD: Cell<isize> = const { Cell::new(0) };
    static WATCHED: Cell<*mut u8> = const { Cell::new(ptr::null_mut()) };
}

// SAFETY: Every block comes from `System` and goes back there as it was asked for; the counts do not allocate.
unsafe impl GlobalAlloc for WatchingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let held = HELD.get() + layout.size() as isize;
        HELD.set(held);
        MOST_HELD.set(MOST_HELD.get().max(held));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        HELD.set(HELD.get() - layout.size() as isize);
        if WATCHED.get() == block {
            WATCHED.set(ptr::null_mut());
        }
        unsafe { System.dealloc(block, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: WatchingAllocator = WatchingAllocator;

unsafe fn cstr(ptr: *const c_char) -> String {
    assert!(!ptr.is_null(), "expected non-null C string");
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

unsafe fn dostring(L: *mut lua_State, code: &CStr) -> c_int {
    let rc = unsafe { luaL_loadstring(L, code.as_ptr()) };
    if rc != LUA_OK {
        return rc;
    }
    unsafe { lua_pcall(L, 0, LUA_MULTRET, 0) }
}

struct StateGuard(*mut lua_State);

impl Drop for StateGuard {
    fn drop(&mut self) {
        unsafe { lua_close(self.0) };
    }
}

#[test]
fn stack_ops_types_and_string_stability() {
    unsafe {
        let L = luaL_newstate();
        assert!(!L.is_null());
        let _guard = StateGuard(L);

        assert_eq!(lua_gettop(L), 0);
        lua_pushnil(L);
        lua_pushboolean(L, 1);
        lua_pushinteger(L, 42);
        lua_pushnumber(L, 3.5);
        lua_pushlstring(L, b"a\0b".as_ptr().cast::<c_char>(), 3);
        lua_pushstring(L, ptr::null()); // Lua 5.1: NULL pushes nil

        assert_eq!(lua_gettop(L), 6);
        assert_eq!(lua_type(L, 1), LUA_TNIL);
        assert_eq!(lua_type(L, 2), LUA_TBOOLEAN);
        assert_eq!(lua_type(L, 3), LUA_TNUMBER);
        assert_eq!(lua_type(L, 4), LUA_TNUMBER);
        assert_eq!(lua_type(L, 5), LUA_TSTRING);
        assert_eq!(lua_type(L, 6), LUA_TNIL);
        assert_eq!(lua_type(L, 99), LUA_TNONE);
        assert_eq!(lua_type(L, 0), LUA_TNONE);

        assert_eq!(cstr(lua_typename(L, LUA_TNONE)), "no value");
        assert_eq!(cstr(lua_typename(L, LUA_TLIGHTUSERDATA)), "userdata");
        assert_eq!(cstr(lua_typename(L, LUA_TUSERDATA)), "userdata");
        assert_eq!(cstr(lua_typename(L, LUA_TTABLE)), "table");

        assert_eq!(lua_toboolean(L, 1), 0);
        assert_eq!(lua_toboolean(L, 2), 1);
        assert_eq!(lua_tointeger(L, 3), 42);
        assert_eq!(lua_tonumber(L, 4).to_bits(), 3.5_f64.to_bits());

        // Embedded NUL string + pointer stability across many subsequent stack pushes (Vec reallocation!).
        let mut slen: usize = 0;
        let sptr = lua_tolstring(L, 5, &mut slen);
        assert_eq!(slen, 3);
        let raw = core::slice::from_raw_parts(sptr.cast::<u8>(), 4);
        assert_eq!(raw, b"a\0b\0");

        for i in 0..200 {
            lua_pushinteger(L, i);
        }
        // `sptr` MUST remain valid after 200 pushes because the string stays at slot 5!
        let raw_after = core::slice::from_raw_parts(sptr.cast::<u8>(), 4);
        assert_eq!(raw_after, b"a\0b\0");

        // Shrink back to 5.
        lua_settop(L, 5);
        assert_eq!(lua_gettop(L), 5);

        // Number-to-string in-place conversion on `lua_tolstring`.
        let mut nlen = 0usize;
        let nptr = lua_tolstring(L, 3, &mut nlen);
        assert_eq!(nlen, 2);
        assert_eq!(cstr(nptr), "42");
        assert_eq!(lua_type(L, 3), LUA_TSTRING);
        assert_eq!(lua_isnumber(L, 3), 1);
        assert_eq!(lua_tointeger(L, 3), 42);

        // Insert / remove / replace / pushvalue.
        lua_pushvalue(L, 3);
        assert_eq!(lua_gettop(L), 6);
        lua_insert(L, 1);
        assert_eq!(cstr(lua_tolstring(L, 1, ptr::null_mut())), "42");
        lua_remove(L, 1);
        assert_eq!(lua_gettop(L), 5);
        lua_pushinteger(L, 999);
        lua_replace(L, 2);
        assert_eq!(lua_gettop(L), 5);
        assert_eq!(lua_tointeger(L, 2), 999);

        // `lua_checkstack`
        assert_eq!(lua_checkstack(L, 100), 1);
        assert_eq!(lua_checkstack(L, 1_000_000), 0);
        assert_eq!(lua_checkstack(L, -1), 0);

        // Null state safety
        assert_eq!(lua_gettop(ptr::null_mut()), 0);
        assert_eq!(lua_type(ptr::null_mut(), 1), LUA_TNONE);
        assert_eq!(luagee_memory_used(ptr::null_mut()), 0);
        assert_eq!(luagee_fuel_used(ptr::null_mut()), 0);
    }
}

#[test]
fn tables_metatables_comparisons_concat_and_next() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        // Table creation, rawgeti/rawseti, field access, deterministic `lua_next`.
        lua_createtable(L, 2, 2);
        lua_pushinteger(L, 10);
        lua_rawseti(L, -2, 1);
        lua_pushinteger(L, 20);
        lua_rawseti(L, -2, 2);
        lua_pushstring(L, c"first".as_ptr());
        lua_setfield(L, -2, c"a".as_ptr());
        lua_pushstring(L, c"second".as_ptr());
        lua_setfield(L, -2, c"b".as_ptr());
        assert_eq!(lua_objlen(L, -1), 2);

        lua_rawgeti(L, -1, 2);
        assert_eq!(lua_tointeger(L, -1), 20);
        lua_settop(L, -2);

        // Iterate with `lua_next` — deterministic order: 1, 2, "a", "b".
        let mut keys = Vec::new();
        lua_pushnil(L);
        while lua_next(L, -2) != 0 {
            lua_pushvalue(L, -2); // duplicate key so tolstring doesn't mutate it during next!
            keys.push(cstr(lua_tolstring(L, -1, ptr::null_mut())));
            lua_settop(L, -3); // pop dup key + value, keep original key
        }
        assert_eq!(keys, vec!["1", "2", "a", "b"]);
        lua_settop(L, 0);

        // Metamethods: __index, __eq, __lt, __concat.
        let rc = dostring(
            L,
            c"
            mt = {
                __index = function(t, k) return 'fallback:' .. k end,
                __eq = function(a, b) return a.v == b.v end,
                __lt = function(a, b) return a.v < b.v end,
                __concat = function(a, b) return tostring(a.v) .. '+' .. tostring(b.v) end,
            }
            t1 = setmetatable({ v = 10 }, mt)
            t2 = setmetatable({ v = 10 }, mt)
            t3 = setmetatable({ v = 25 }, mt)
            ",
        );
        assert_eq!(rc, LUA_OK);

        lua_getfield(L, LUA_GLOBALSINDEX, c"t1".as_ptr());
        lua_getfield(L, LUA_GLOBALSINDEX, c"t2".as_ptr());
        lua_getfield(L, LUA_GLOBALSINDEX, c"t3".as_ptr());

        assert_eq!(lua_rawequal(L, 1, 2), 0);
        assert_eq!(lua_equal(L, 1, 2), 1);
        assert_eq!(lua_equal(L, 1, 3), 0);
        assert_eq!(lua_lessthan(L, 1, 3), 1);
        assert_eq!(lua_lessthan(L, 3, 1), 0);

        lua_getfield(L, 1, c"missing".as_ptr());
        assert_eq!(
            cstr(lua_tolstring(L, -1, ptr::null_mut())),
            "fallback:missing"
        );
        lua_settop(L, -2);

        // Concat t1 .. t3 via __concat
        lua_pushvalue(L, 1);
        lua_pushvalue(L, 3);
        lua_concat(L, 2);
        assert_eq!(cstr(lua_tolstring(L, -1, ptr::null_mut())), "10+25");
    }
}

unsafe extern "C-unwind" fn counter_closure(L: *mut lua_State) -> c_int {
    unsafe {
        let cur = lua_tointeger(L, lua_upvalueindex(1));
        let step = luaL_optinteger(L, 1, 1);
        let next = cur + step;
        lua_pushinteger(L, next);
        lua_replace(L, lua_upvalueindex(1));
        lua_pushinteger(L, next);
        1
    }
}

unsafe extern "C-unwind" fn read_env_fn(L: *mut lua_State) -> c_int {
    unsafe {
        lua_getfield(L, LUA_ENVIRONINDEX, c"secret".as_ptr());
        1
    }
}

#[test]
fn c_closures_upvalues_and_environments() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        // C closure with mutable upvalue
        lua_pushinteger(L, 100);
        lua_pushcclosure(L, Some(counter_closure), 1);
        assert_eq!(lua_iscfunction(L, -1), 1);
        assert!(lua_tocfunction(L, -1).is_some());

        // Inspect/mutate C upvalue via `lua_getupvalue` / `lua_setupvalue`
        let uname = lua_getupvalue(L, -1, 1);
        assert!(!uname.is_null());
        assert_eq!(lua_tointeger(L, -1), 100);
        lua_settop(L, -2);

        lua_pushinteger(L, 200);
        assert!(!lua_setupvalue(L, -2, 1).is_null());
        assert!(lua_getupvalue(L, -1, 2).is_null());

        lua_setfield(L, LUA_GLOBALSINDEX, c"counter".as_ptr());

        assert_eq!(
            dostring(L, c"return counter(), counter(5), counter(10)"),
            LUA_OK
        );
        assert_eq!(lua_tointeger(L, 1), 201);
        assert_eq!(lua_tointeger(L, 2), 206);
        assert_eq!(lua_tointeger(L, 3), 216);
        lua_settop(L, 0);

        // C closure custom environment (`lua_setfenv` + `LUA_ENVIRONINDEX`)
        lua_pushcclosure(L, Some(read_env_fn), 0);
        lua_createtable(L, 0, 1);
        lua_pushstring(L, c"from_c_env".as_ptr());
        lua_setfield(L, -2, c"secret".as_ptr());
        assert_eq!(lua_setfenv(L, -2), 1);
        lua_setfield(L, LUA_GLOBALSINDEX, c"read_env".as_ptr());

        assert_eq!(dostring(L, c"return read_env()"), LUA_OK);
        assert_eq!(cstr(lua_tolstring(L, -1, ptr::null_mut())), "from_c_env");
        lua_settop(L, 0);

        // Lua closure `lua_getupvalue` / `lua_setupvalue`
        assert_eq!(
            dostring(L, c"local x = 7; return function() return x end"),
            LUA_OK
        );
        let nm = lua_getupvalue(L, -1, 1);
        assert_eq!(cstr(nm), "x");
        assert_eq!(lua_tointeger(L, -1), 7);
        lua_settop(L, -2);
        lua_pushinteger(L, 77);
        assert_eq!(cstr(lua_setupvalue(L, -2, 1)), "x");
        assert_eq!(lua_pcall(L, 0, 1, 0), LUA_OK);
        assert_eq!(lua_tointeger(L, -1), 77);
    }
}

#[repr(C)]
struct PairUd {
    a: i64,
    b: i64,
}

unsafe extern "C-unwind" fn pair_sum(L: *mut lua_State) -> c_int {
    unsafe {
        let p = luaL_checkudata(L, 1, c"PairUd".as_ptr()).cast::<PairUd>();
        lua_pushinteger(L, ((*p).a + (*p).b) as lua_Integer);
        1
    }
}

#[test]
fn full_and_light_userdata_with_metatables_and_gc() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        // Full userdata alignment & size
        let zero_ud = lua_newuserdata(L, 0);
        assert!(!zero_ud.is_null());
        assert_eq!(lua_objlen(L, -1), 0);
        assert_eq!(lua_type(L, -1), LUA_TUSERDATA);
        assert_eq!(lua_isuserdata(L, -1), 1);
        lua_settop(L, 0);

        assert_eq!(luaL_newmetatable(L, c"PairUd".as_ptr()), 1);
        assert_eq!(luaL_newmetatable(L, c"PairUd".as_ptr()), 0);
        lua_settop(L, -2);
        lua_pushcclosure(L, Some(pair_sum), 0);
        lua_setfield(L, -2, c"sum".as_ptr());
        lua_pushvalue(L, -1);
        lua_setfield(L, -2, c"__index".as_ptr());
        lua_settop(L, 0);

        let raw = lua_newuserdata(L, core::mem::size_of::<PairUd>());
        assert!(!raw.is_null());
        assert_eq!(raw as usize % 16, 0, "userdata must be 16-byte aligned");
        assert_eq!(lua_objlen(L, -1), core::mem::size_of::<PairUd>());
        let pair = raw.cast::<PairUd>();
        (*pair).a = 19;
        (*pair).b = 23;

        // Attach userdata environment table too
        lua_createtable(L, 0, 1);
        lua_pushstring(L, c"ud_tag".as_ptr());
        lua_setfield(L, -2, c"tag".as_ptr());
        assert_eq!(lua_setfenv(L, -2), 1);

        lua_getfield(L, LUA_REGISTRYINDEX, c"PairUd".as_ptr());
        assert_eq!(lua_setmetatable(L, -2), 1);

        // Verify userdata env
        lua_getfenv(L, -1);
        lua_getfield(L, -1, c"tag".as_ptr());
        assert_eq!(cstr(lua_tolstring(L, -1, ptr::null_mut())), "ud_tag");
        lua_settop(L, -3);

        lua_setfield(L, LUA_GLOBALSINDEX, c"mypair".as_ptr());

        assert_eq!(dostring(L, c"return mypair:sum()"), LUA_OK);
        assert_eq!(lua_tointeger(L, -1), 42);
        lua_settop(L, 0);

        // Light userdata pointer equality & registry keying!
        let mut sentinel_a: i32 = 1;
        let mut sentinel_b: i32 = 2;
        let pa = ptr::addr_of_mut!(sentinel_a).cast::<c_void>();
        let pb = ptr::addr_of_mut!(sentinel_b).cast::<c_void>();

        lua_pushlightuserdata(L, pa);
        assert_eq!(lua_type(L, -1), LUA_TLIGHTUSERDATA);
        assert_eq!(lua_isuserdata(L, -1), 1);
        assert_eq!(lua_touserdata(L, -1), pa);
        lua_pushstring(L, c"stored_under_pa".as_ptr());
        lua_settable(L, LUA_REGISTRYINDEX);

        // Look up again with a FRESH `lua_pushlightuserdata(L, pa)` after a full GC!
        assert_eq!(lua_gc(L, LUA_GCCOLLECT, 0), 0);
        lua_pushlightuserdata(L, pa);
        lua_gettable(L, LUA_REGISTRYINDEX);
        assert_eq!(
            cstr(lua_tolstring(L, -1, ptr::null_mut())),
            "stored_under_pa"
        );
        lua_settop(L, 0);

        // Equality in Lua scripts and `lua_rawequal`
        lua_pushlightuserdata(L, pa);
        lua_setfield(L, LUA_GLOBALSINDEX, c"lud1".as_ptr());
        lua_pushlightuserdata(L, pa);
        lua_setfield(L, LUA_GLOBALSINDEX, c"lud2".as_ptr());
        lua_pushlightuserdata(L, pb);
        lua_setfield(L, LUA_GLOBALSINDEX, c"lud3".as_ptr());

        assert_eq!(
            dostring(
                L,
                c"return lud1 == lud2, rawequal(lud1, lud2), lud1 == lud3, type(lud1)"
            ),
            LUA_OK
        );
        assert_eq!(lua_toboolean(L, 1), 1);
        assert_eq!(lua_toboolean(L, 2), 1);
        assert_eq!(lua_toboolean(L, 3), 0);
        assert_eq!(cstr(lua_tolstring(L, 4, ptr::null_mut())), "userdata");
        lua_settop(L, 0);

        // `luaL_checkudata` must reject light userdata!
        lua_pushcclosure(L, Some(pair_sum), 0);
        lua_pushlightuserdata(L, pa);
        assert_eq!(lua_pcall(L, 1, 1, 0), LUA_ERRRUN);
        assert!(cstr(lua_tolstring(L, -1, ptr::null_mut())).contains("PairUd expected"));
    }
}

unsafe extern "C-unwind" fn nested_reentry_cb(L: *mut lua_State) -> c_int {
    unsafe {
        let depth = luaL_checkinteger(L, 1);
        if depth <= 0 {
            lua_pushinteger(L, 1);
            return 1;
        }
        // Call back into Lua `recurse(depth - 1)` via `lua_pcall`!
        lua_getfield(L, LUA_GLOBALSINDEX, c"recurse".as_ptr());
        lua_pushinteger(L, depth - 1);
        let rc = lua_pcall(L, 1, 1, 0);
        if rc != LUA_OK {
            lua_error(L);
        }
        let sub = lua_tointeger(L, -1);
        lua_pushinteger(L, sub + depth);
        1
    }
}

unsafe extern "C-unwind" fn raise_table_error(L: *mut lua_State) -> c_int {
    unsafe {
        lua_createtable(L, 0, 1);
        lua_pushinteger(L, 404);
        lua_setfield(L, -2, c"code".as_ptr());
        lua_error(L);
        0
    }
}

unsafe extern "C-unwind" fn raise_laux_error(L: *mut lua_State) -> c_int {
    unsafe {
        let _ = luaL_checknumber(L, 1);
        0
    }
}

unsafe extern "C-unwind" fn cpcall_worker(L: *mut lua_State) -> c_int {
    unsafe {
        let flag = lua_touserdata(L, 1).cast::<i32>();
        if *flag < 0 {
            luagee_laux_error_str(L, c"cpcall boom".as_ptr());
        }
        *flag = 1234;
        0
    }
}

#[test]
fn nested_reentrancy_and_lua_error_unwinding() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        lua_pushcclosure(L, Some(nested_reentry_cb), 0);
        lua_setfield(L, LUA_GLOBALSINDEX, c"c_step".as_ptr());
        lua_pushcclosure(L, Some(raise_table_error), 0);
        lua_setfield(L, LUA_GLOBALSINDEX, c"throw_tbl".as_ptr());
        lua_pushcclosure(L, Some(raise_laux_error), 0);
        lua_setfield(L, LUA_GLOBALSINDEX, c"need_num".as_ptr());

        assert_eq!(
            dostring(
                L,
                c"
                function recurse(n)
                    return c_step(n)
                end
                return recurse(10)
                "
            ),
            LUA_OK
        );
        // 1 + (1 + 2 + ... + 10) = 56
        assert_eq!(lua_tointeger(L, -1), 56);
        lua_settop(L, 0);

        // Table error thrown from C, caught in Lua `pcall`
        assert_eq!(
            dostring(L, c"local ok, err = pcall(throw_tbl); return ok, err.code"),
            LUA_OK
        );
        assert_eq!(lua_toboolean(L, 1), 0);
        assert_eq!(lua_tointeger(L, 2), 404);
        lua_settop(L, 0);

        // Table error thrown from C, caught by C `lua_pcall`
        lua_getfield(L, LUA_GLOBALSINDEX, c"throw_tbl".as_ptr());
        assert_eq!(lua_pcall(L, 0, 1, 0), LUA_ERRRUN);
        assert_eq!(lua_type(L, -1), LUA_TTABLE);
        lua_getfield(L, -1, c"code".as_ptr());
        assert_eq!(lua_tointeger(L, -1), 404);
        lua_settop(L, 0);

        // `luaL_checknumber` error inside C callback caught by `lua_pcall` with custom error handler!
        assert_eq!(
            dostring(
                L,
                c"
                function handler(msg) return 'WRAPPED:' .. tostring(msg) end
                function bad_handler() error('handler failed') end
                function call_bad() return need_num('not_a_number') end
                "
            ),
            LUA_OK
        );

        lua_getfield(L, LUA_GLOBALSINDEX, c"handler".as_ptr());
        lua_getfield(L, LUA_GLOBALSINDEX, c"call_bad".as_ptr());
        assert_eq!(lua_pcall(L, 0, 0, 1), LUA_ERRRUN);
        let msg = cstr(lua_tolstring(L, -1, ptr::null_mut()));
        assert!(msg.starts_with("WRAPPED:"), "got: {msg}");
        assert!(msg.contains("number expected, got string"), "got: {msg}");
        lua_settop(L, 0);

        // Failing error handler returns `LUA_ERRERR`
        lua_getfield(L, LUA_GLOBALSINDEX, c"bad_handler".as_ptr());
        lua_getfield(L, LUA_GLOBALSINDEX, c"call_bad".as_ptr());
        assert_eq!(lua_pcall(L, 0, 0, 1), LUA_ERRERR);
        lua_settop(L, 0);

        // `lua_cpcall` success and failure
        let mut val: i32 = 1;
        assert_eq!(
            lua_cpcall(
                L,
                Some(cpcall_worker),
                ptr::addr_of_mut!(val).cast::<c_void>()
            ),
            LUA_OK
        );
        assert_eq!(val, 1234);

        let mut bad_val: i32 = -1;
        assert_eq!(
            lua_cpcall(
                L,
                Some(cpcall_worker),
                ptr::addr_of_mut!(bad_val).cast::<c_void>()
            ),
            LUA_ERRRUN
        );
        assert!(cstr(lua_tolstring(L, -1, ptr::null_mut())).contains("cpcall boom"));
        lua_settop(L, 0);

        // State remains completely healthy after all caught errors!
        assert_eq!(dostring(L, c"return 2 + 2"), LUA_OK);
        assert_eq!(lua_tointeger(L, -1), 4);
    }
}

unsafe extern "C-unwind" fn c_yield_fn(L: *mut lua_State) -> c_int {
    unsafe {
        let x = luaL_checkinteger(L, 1);
        lua_pushinteger(L, x * 10);
        lua_yield(L, 1)
    }
}

#[test]
fn coroutines_resume_yield_and_status() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        lua_pushcclosure(L, Some(c_yield_fn), 0);
        lua_setfield(L, LUA_GLOBALSINDEX, c"cyield".as_ptr());

        let co = lua_newthread(L);
        assert!(!co.is_null());
        assert_eq!(lua_type(L, -1), LUA_TTHREAD);
        assert_eq!(lua_tothread(L, -1), co);
        assert_eq!(lua_status(co), LUA_OK);

        // `lua_pushthread` returns 1 on main thread, 0 on coroutine.
        assert_eq!(lua_pushthread(L), 1);
        lua_settop(L, -2);
        assert_eq!(lua_pushthread(co), 0);
        lua_settop(co, 0);

        let rc = luaL_loadstring(
            co,
            c"
            local a = ...
            local b = coroutine.yield(a + 1, a + 2)
            local c = cyield(b)
            return c + 5
            "
            .as_ptr(),
        );
        assert_eq!(rc, LUA_OK);
        lua_pushinteger(co, 10);

        // First resume -> yields 11, 12
        assert_eq!(lua_resume(co, 1), LUA_YIELD);
        assert_eq!(lua_status(co), LUA_YIELD);
        assert_eq!(lua_gettop(co), 2);
        assert_eq!(lua_tointeger(co, 1), 11);
        assert_eq!(lua_tointeger(co, 2), 12);

        // Second resume with 7 -> C function `cyield(7)` yields 70!
        lua_settop(co, 0);
        lua_pushinteger(co, 7);
        assert_eq!(lua_resume(co, 1), LUA_YIELD);
        assert_eq!(lua_status(co), LUA_YIELD);
        assert_eq!(lua_gettop(co), 1);
        assert_eq!(lua_tointeger(co, 1), 70);

        // Third resume with 3 -> returns 8
        lua_settop(co, 0);
        lua_pushinteger(co, 3);
        assert_eq!(lua_resume(co, 1), LUA_OK);
        assert_eq!(lua_status(co), LUA_OK);
        assert_eq!(lua_gettop(co), 1);
        assert_eq!(lua_tointeger(co, 1), 8);

        // Coroutine that raises an error
        let co_err = lua_newthread(L);
        assert_eq!(
            luaL_loadstring(co_err, c"error('co_fail')".as_ptr()),
            LUA_OK
        );
        assert_eq!(lua_resume(co_err, 0), LUA_ERRRUN);
        assert_eq!(lua_status(co_err), LUA_ERRRUN);
        assert!(cstr(lua_tolstring(co_err, -1, ptr::null_mut())).contains("co_fail"));
    }
}

unsafe extern "C-unwind" fn inspect_caller(L: *mut lua_State) -> c_int {
    unsafe {
        let mut ar: lua_Debug = core::mem::zeroed();
        assert_eq!(lua_getstack(L, 1, &mut ar), 1);
        assert_eq!(lua_getinfo(L, c"Slu".as_ptr(), &mut ar), 1);
        lua_pushstring(L, ar.what);
        lua_pushinteger(L, ar.currentline as lua_Integer);
        lua_pushstring(L, ar.short_src.as_ptr());
        3
    }
}

#[test]
fn auxlib_ref_buffer_register_option_load_and_debug() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        // `luaL_ref` / `luaL_unref` across GC
        lua_pushnil(L);
        assert_eq!(luaL_ref(L, LUA_REGISTRYINDEX), LUA_REFNIL);

        lua_createtable(L, 0, 1);
        lua_pushstring(L, c"kept_alive".as_ptr());
        lua_setfield(L, -2, c"msg".as_ptr());
        let r1 = luaL_ref(L, LUA_REGISTRYINDEX);
        assert!(r1 > 0);
        assert_eq!(lua_gettop(L), 0);

        assert_eq!(lua_gc(L, LUA_GCCOLLECT, 0), 0);
        lua_rawgeti(L, LUA_REGISTRYINDEX, r1);
        lua_getfield(L, -1, c"msg".as_ptr());
        assert_eq!(cstr(lua_tolstring(L, -1, ptr::null_mut())), "kept_alive");
        lua_settop(L, 0);

        luaL_unref(L, LUA_REGISTRYINDEX, r1);
        lua_pushinteger(L, 555);
        let r2 = luaL_ref(L, LUA_REGISTRYINDEX);
        assert_eq!(r2, r1, "freed ref slot must be reused");
        luaL_unref(L, LUA_REGISTRYINDEX, r2);

        // `luaL_Buffer` across multiple 8 KiB buffer flushes
        let mut buf: luaL_Buffer = core::mem::zeroed();
        luaL_buffinit(L, &mut buf);
        for _ in 0..20_000 {
            luaL_addchar(&mut buf, b'x' as c_char);
        }
        luaL_addstring(&mut buf, c"_tail".as_ptr());
        luaL_pushresult(&mut buf);
        let mut out_len = 0usize;
        let out_ptr = lua_tolstring(L, -1, &mut out_len);
        assert_eq!(out_len, 20_005);
        let slice = core::slice::from_raw_parts(out_ptr.cast::<u8>(), out_len);
        assert!(slice.ends_with(b"xxx_tail"));
        lua_settop(L, 0);

        // `luaL_gsub`
        let res = luaL_gsub(L, c"foo-bar-foo".as_ptr(), c"foo".as_ptr(), c"baz".as_ptr());
        assert_eq!(cstr(res), "baz-bar-baz");
        lua_settop(L, 0);

        // `luaL_register` + `luaL_checkoption` + `lua_getstack`/`lua_getinfo`
        unsafe extern "C-unwind" fn pick_opt(L: *mut lua_State) -> c_int {
            unsafe {
                let opts = [c"alpha".as_ptr(), c"beta".as_ptr(), ptr::null()];
                let idx = luaL_checkoption(L, 1, c"alpha".as_ptr(), opts.as_ptr());
                lua_pushinteger(L, idx as lua_Integer);
                1
            }
        }
        let regs = [
            luaL_Reg {
                name: c"pick".as_ptr(),
                func: Some(pick_opt),
            },
            luaL_Reg {
                name: c"caller".as_ptr(),
                func: Some(inspect_caller),
            },
            luaL_Reg {
                name: ptr::null(),
                func: None,
            },
        ];
        luaL_register(L, c"mylib".as_ptr(), regs.as_ptr());
        lua_settop(L, 0);

        assert_eq!(
            dostring(L, c"return mylib.pick(), mylib.pick('beta')"),
            LUA_OK
        );
        assert_eq!(lua_tointeger(L, 1), 0);
        assert_eq!(lua_tointeger(L, 2), 1);
        lua_settop(L, 0);

        let src = b"\nlocal function f()\n  return mylib.caller()\nend\nreturn f()\n";
        assert_eq!(
            luaL_loadbuffer(
                L,
                src.as_ptr().cast::<c_char>(),
                src.len(),
                c"@debug_test.lua".as_ptr()
            ),
            LUA_OK
        );
        assert_eq!(lua_pcall(L, 0, 3, 0), LUA_OK);
        assert_eq!(cstr(lua_tolstring(L, 1, ptr::null_mut())), "Lua");
        assert_eq!(lua_tointeger(L, 2), 3);
        assert_eq!(cstr(lua_tolstring(L, 3, ptr::null_mut())), "debug_test.lua");
        lua_settop(L, 0);

        // Custom `lua_Reader` with `lua_load`
        struct ReaderState<'a> {
            chunks: &'a [&'a [u8]],
            idx: usize,
        }
        unsafe extern "C-unwind" fn chunk_reader(
            _L: *mut lua_State,
            ud: *mut c_void,
            sz: *mut usize,
        ) -> *const c_char {
            let st = unsafe { &mut *ud.cast::<ReaderState<'_>>() };
            if st.idx >= st.chunks.len() {
                unsafe { *sz = 0 };
                return ptr::null();
            }
            let c = st.chunks[st.idx];
            st.idx += 1;
            unsafe { *sz = c.len() };
            c.as_ptr().cast::<c_char>()
        }
        let mut rstate = ReaderState {
            chunks: &[b"local a = 20; ", b"return a + 22"],
            idx: 0,
        };
        assert_eq!(
            lua_load(
                L,
                Some(chunk_reader),
                ptr::addr_of_mut!(rstate).cast::<c_void>(),
                c"=reader_chunk".as_ptr()
            ),
            LUA_OK
        );
        assert_eq!(lua_pcall(L, 0, 1, 0), LUA_OK);
        assert_eq!(lua_tointeger(L, -1), 42);
    }
}

#[test]
fn sandbox_limits_fuel_memory_and_determinism() {
    unsafe {
        let mut lim: luagee_Limits = core::mem::zeroed();
        luagee_default_limits(&mut lim);
        assert_eq!(lim.math_mode, LUAGEE_MATH_DETERMINISTIC);
        lim.fuel_per_call = 2_000;
        lim.fuel_per_tick = 5_000;
        lim.memory = 256 * 1024;

        let keys_a = luagee_Keys {
            hash_k0: 0x1111_2222_3333_4444,
            hash_k1: 0x5555_6666_7777_8888,
            random_seed: 98765,
        };
        let keys_b = luagee_Keys {
            hash_k0: 0xDEAD_BEEF_CAFE_BABE,
            hash_k1: 0x0123_4567_89AB_CDEF,
            random_seed: 98765,
        };

        let L1 = luagee_newstate_with_limits(&lim, &keys_a);
        let L2 = luagee_newstate_with_limits(&lim, &keys_b);
        assert!(!L1.is_null() && !L2.is_null());
        let _g1 = StateGuard(L1);
        let _g2 = StateGuard(L2);

        // Fresh state has NO stdlibs open until `luaL_openlibs` or `luaopen_*`.
        assert_eq!(dostring(L1, c"return math, io, os"), LUA_OK);
        assert_eq!(lua_type(L1, 1), LUA_TNIL);
        assert_eq!(lua_type(L1, 2), LUA_TNIL);
        assert_eq!(lua_type(L1, 3), LUA_TNIL);
        lua_settop(L1, 0);

        luaL_openlibs(L1);
        luaL_openlibs(L2);

        // Sandbox: `io` and `os` stay nil even after `luaL_openlibs`!
        assert_eq!(dostring(L1, c"return io, os, bit.band(0xff, 0x0f)"), LUA_OK);
        assert_eq!(lua_type(L1, 1), LUA_TNIL);
        assert_eq!(lua_type(L1, 2), LUA_TNIL);
        assert_eq!(lua_tointeger(L1, 3), 0x0f);
        lua_settop(L1, 0);

        // Determinism: `math.sin(1.0)`, `math.random()`, and `pairs()` MUST match bit-for-bit across different hash keys!
        let det_script = c"
            local t = {}
            t.zebra = 1; t.alpha = 2; t.mango = 3; t.beta = 4
            local order = {}
            for k, v in pairs(t) do order[#order + 1] = k .. '=' .. v end
            return math.sin(1.0), math.random(), table.concat(order, ',')
        ";
        assert_eq!(dostring(L1, det_script), LUA_OK);
        assert_eq!(dostring(L2, det_script), LUA_OK);

        let sin1 = lua_tonumber(L1, 1);
        let sin2 = lua_tonumber(L2, 1);
        assert_eq!(sin1.to_bits(), sin2.to_bits());
        assert_eq!(sin1.to_bits(), luagee::number::det::sin(1.0).to_bits());
        assert_eq!(lua_tonumber(L1, 2).to_bits(), lua_tonumber(L2, 2).to_bits());
        assert_eq!(
            cstr(lua_tolstring(L1, 3, ptr::null_mut())),
            cstr(lua_tolstring(L2, 3, ptr::null_mut()))
        );
        assert_eq!(
            cstr(lua_tolstring(L1, 3, ptr::null_mut())),
            "zebra=1,alpha=2,mango=3,beta=4"
        );
        lua_settop(L1, 0);
        lua_settop(L2, 0);

        // `luagee_set_keys` rehashes live tables/strings cleanly!
        assert_eq!(
            dostring(L1, c"live_tbl = { hello = 123, world = 456 }"),
            LUA_OK
        );
        assert_eq!(luagee_set_keys(L1, &keys_b), 0);
        assert_eq!(
            dostring(L1, c"return live_tbl.hello, live_tbl.world"),
            LUA_OK
        );
        assert_eq!(lua_tointeger(L1, 1), 123);
        assert_eq!(lua_tointeger(L1, 2), 456);
        lua_settop(L1, 0);

        // Fuel metering & uncatchable infinite loop protection!
        assert!(luagee_fuel_used(L1) > 0);
        luagee_reset_tick_fuel(L1);
        assert_eq!(luagee_fuel_used(L1), 0);

        // Even wrapped in Lua `pcall`, an infinite loop cannot escape fuel_per_call!
        let rc = dostring(L1, c"pcall(function() while true do end end)");
        assert_eq!(rc, LUA_ERRRUN);
        assert!(cstr(lua_tolstring(L1, -1, ptr::null_mut())).contains("fuel"));
        lua_settop(L1, 0);

        // Memory limit returns `LUA_ERRMEM` with "not enough memory" and does not crash host!
        luagee_reset_tick_fuel(L1);
        lim.fuel_per_call = 500_000;
        lim.fuel_per_tick = 2_000_000;
        assert_eq!(luagee_set_limits(L1, &lim), 0);

        let rc_oom = dostring(
            L1,
            c"local t = {}; for i = 1, 100000 do t[i] = string.rep('a', 64) end",
        );
        assert_eq!(rc_oom, LUA_ERRMEM);
        assert_eq!(
            cstr(lua_tolstring(L1, -1, ptr::null_mut())),
            "not enough memory"
        );
        lua_settop(L1, 0);

        // Verify GC root non-leakage under repeated pushes/pops + C callbacks
        assert_eq!(lua_gc(L1, LUA_GCCOLLECT, 0), 0);
        let mem_before = luagee_memory_used(L1);
        for _ in 0..1000 {
            lua_createtable(L1, 4, 4);
            lua_pushstring(L1, c"temporary_string_value".as_ptr());
            lua_setfield(L1, -2, c"k".as_ptr());
            lua_settop(L1, 0);
        }
        assert_eq!(lua_gc(L1, LUA_GCCOLLECT, 0), 0);
        let mem_after = luagee_memory_used(L1);
        assert!(
            mem_after <= mem_before + 8192,
            "memory grew unexpectedly: before={mem_before}, after={mem_after}"
        );
    }
}

#[test]
fn selective_stdlib_openers_and_auxlib_extras() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);

        // Open `table` BEFORE `package` — must succeed cleanly without requiring `package` first!
        assert_eq!(luaopen_table(L), 1);
        assert_eq!(lua_type(L, -1), LUA_TTABLE);
        lua_settop(L, 0);

        assert_eq!(luaopen_base(L), 2);
        assert_eq!(lua_type(L, 1), LUA_TTABLE);
        assert_eq!(lua_type(L, 2), LUA_TTABLE);
        lua_settop(L, 0);

        assert_eq!(luaopen_string(L), 1);
        assert_eq!(luaopen_math(L), 1);
        assert_eq!(luaopen_debug(L), 1);
        assert_eq!(luaopen_package(L), 1);
        assert_eq!(luaopen_bit(L), 1);
        assert_eq!(luaopen_utf8(L), 1);
        lua_settop(L, 0);

        assert_eq!(
            dostring(
                L,
                c"return string.upper('ok'), table.concat({'a','b'}, '-'), bit.bxor(5, 3), type(debug.traceback), utf8.len(utf8.char(65, 0x20AC, 0x1F600)), require('table.nkeys')({a=1,b=2}), #require('string.buffer').new():put('hi')"
            ),
            LUA_OK
        );
        assert_eq!(cstr(lua_tolstring(L, 1, ptr::null_mut())), "OK");
        assert_eq!(cstr(lua_tolstring(L, 2, ptr::null_mut())), "a-b");
        assert_eq!(lua_tointeger(L, 3), 6);
        assert_eq!(cstr(lua_tolstring(L, 4, ptr::null_mut())), "function");
        assert_eq!(lua_tointeger(L, 5), 3);
        assert_eq!(lua_tointeger(L, 6), 2);
        assert_eq!(lua_tointeger(L, 7), 2);
        lua_settop(L, 0);

        // `luaL_openlib` with shared upvalue + dotted module path
        unsafe extern "C-unwind" fn add_shared(L: *mut lua_State) -> c_int {
            unsafe {
                let base = lua_tointeger(L, lua_upvalueindex(1));
                luaL_checkany(L, 1);
                luaL_checktype(L, 1, LUA_TNUMBER);
                let n = luaL_optnumber(L, 1, 0.0);
                let tag = luaL_optlstring(L, 2, c"def".as_ptr(), ptr::null_mut());
                luaL_checkstack(L, 4, c"room".as_ptr());
                lua_pushinteger(L, base + (n as lua_Integer));
                lua_pushstring(L, tag);
                2
            }
        }
        let regs = [
            luaL_Reg {
                name: c"add".as_ptr(),
                func: Some(add_shared),
            },
            luaL_Reg {
                name: ptr::null(),
                func: None,
            },
        ];
        lua_pushinteger(L, 50);
        luaL_openlib(L, c"ns.sub".as_ptr(), regs.as_ptr(), 1);
        assert_eq!(lua_type(L, -1), LUA_TTABLE);
        lua_settop(L, 0);

        assert_eq!(dostring(L, c"return ns.sub.add(7)"), LUA_OK);
        assert_eq!(lua_tointeger(L, 1), 57);
        assert_eq!(cstr(lua_tolstring(L, 2, ptr::null_mut())), "def");
        lua_settop(L, 0);

        // `luaL_getmetafield` and `luaL_callmeta`
        assert_eq!(
            dostring(
                L,
                c"return setmetatable({x=9}, { __tostring = function(t) return 'X=' .. t.x end })"
            ),
            LUA_OK
        );
        assert_eq!(luaL_getmetafield(L, 1, c"__tostring".as_ptr()), 1);
        assert_eq!(lua_type(L, -1), LUA_TFUNCTION);
        lua_settop(L, 1);
        assert_eq!(luaL_callmeta(L, 1, c"__tostring".as_ptr()), 1);
        assert_eq!(cstr(lua_tolstring(L, -1, ptr::null_mut())), "X=9");
        lua_settop(L, 0);

        // `lua_xmove` + `lua_topointer`
        let co = lua_newthread(L);
        assert!(!lua_topointer(L, -1).is_null());
        lua_pushinteger(L, 11);
        lua_pushstring(L, c"moved".as_ptr());
        lua_xmove(L, co, 2);
        assert_eq!(lua_gettop(co), 2);
        assert_eq!(lua_tointeger(co, 1), 11);
        assert_eq!(cstr(lua_tolstring(co, 2, ptr::null_mut())), "moved");
        lua_settop(co, 0);
        lua_settop(L, 0);

        // `lua_gc` step/count/countb & `lua_getallocf`/`lua_setallocf`
        assert!(lua_gc(L, LUA_GCCOUNT, 0) >= 0);
        assert!(lua_gc(L, LUA_GCCOUNTB, 0) < 1024);
        let _ = lua_gc(L, LUA_GCSTEP, 4);

        let mut ud_val: i32 = 99;
        let ud_ptr = ptr::addr_of_mut!(ud_val).cast::<c_void>();
        lua_setallocf(L, None, ud_ptr);
        let mut got_ud: *mut c_void = ptr::null_mut();
        assert!(lua_getallocf(L, &mut got_ud).is_none());
        assert_eq!(got_ud, ud_ptr);

        // `luaL_loadfile` missing file -> `LUA_ERRFILE`
        assert_eq!(
            luaL_loadfile(L, c"/nonexistent/luagee_capi_test_missing.lua".as_ptr()),
            LUA_ERRFILE
        );
        lua_settop(L, 0);

        // `luaL_loadfile` valid file with shebang
        let tmp_path = std::env::temp_dir().join("luagee_capi_loadfile_test.lua");
        std::fs::write(&tmp_path, b"#!/usr/bin/env lua\nreturn 123 + 456\n").unwrap();
        let path_c = format!("{}\0", tmp_path.display());
        assert_eq!(luaL_loadfile(L, path_c.as_ptr().cast::<c_char>()), LUA_OK);
        let _ = std::fs::remove_file(&tmp_path);
        assert_eq!(lua_pcall(L, 0, 1, 0), LUA_OK);
        assert_eq!(lua_tointeger(L, -1), 579);
    }
}

unsafe extern "C-unwind" fn report_inflight_fuel(L: *mut lua_State) -> c_int {
    unsafe {
        let used = luagee_fuel_used(L);
        lua_pushinteger(L, used as lua_Integer);
        1
    }
}

#[test]
fn limits_roundtrip_and_inflight_fuel_tracking() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        let mut lim: luagee_Limits = core::mem::zeroed();
        luagee_default_limits(&mut lim);
        assert_eq!(luagee_get_limits(L, &mut lim), 0);
        assert_eq!(
            lim.struct_size,
            core::mem::size_of::<luagee_Limits>() as u32
        );
        assert_eq!(lim.math_mode, LUAGEE_MATH_DETERMINISTIC);

        // Invalid memory limit (< 64 KiB) must be rejected cleanly.
        let mut bad = lim;
        bad.memory = 1024;
        assert_ne!(luagee_set_limits(L, &bad), 0);
        assert!(luagee_newstate_with_limits(&bad, ptr::null()).is_null());

        // Live in-flight fuel measurement inside a C callback
        lua_pushcclosure(L, Some(report_inflight_fuel), 0);
        lua_setfield(L, LUA_GLOBALSINDEX, c"fuel_now".as_ptr());
        luagee_reset_tick_fuel(L);
        assert_eq!(
            dostring(
                L,
                c"local s = 0; for i = 1, 50 do s = s + i end; return fuel_now()"
            ),
            LUA_OK
        );
        let inflight = lua_tointeger(L, -1);
        assert!(
            inflight > 0,
            "expected positive in-flight fuel, got {inflight}"
        );
        lua_settop(L, 0);

        // Switching math_mode after `luaL_openlibs` takes effect immediately.
        lim.math_mode = LUAGEE_MATH_NATIVE;
        lim.fuel_per_call /= 2;
        assert_eq!(luagee_set_limits(L, &lim), 0);
        assert_eq!(
            luagee_fuel_used(L),
            0,
            "the new tick must discard the finished call's larger fuel budget"
        );
        let mut readback: luagee_Limits = core::mem::zeroed();
        luagee_default_limits(&mut readback);
        assert_eq!(luagee_get_limits(L, &mut readback), 0);
        assert_eq!(readback.math_mode, LUAGEE_MATH_NATIVE);
        assert_eq!(dostring(L, c"return math.sin(1.0)"), LUA_OK);
        assert_eq!(lua_tonumber(L, -1).to_bits(), 1.0_f64.sin().to_bits());
    }
}

#[test]
fn audit_soundness_bounds_and_edge_cases() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        // 1. Light userdata must NOT have fenv (`lua_getfenv` -> nil, `lua_setfenv` -> 0).
        let mut tag: i32 = 7;
        let ptr_tag = ptr::addr_of_mut!(tag).cast::<c_void>();
        lua_pushlightuserdata(L, ptr_tag);
        lua_getfenv(L, -1);
        assert_eq!(
            lua_type(L, -1),
            LUA_TNIL,
            "light userdata must have nil fenv"
        );
        lua_settop(L, -2);
        lua_createtable(L, 0, 0);
        assert_eq!(
            lua_setfenv(L, -2),
            0,
            "lua_setfenv must fail on light userdata"
        );
        lua_settop(L, 0);

        // 2. `lua_settop` with huge index must be bounded by `LUAI_MAXSTACK` (never OOM-abort).
        lua_settop(L, 1_000_000);
        assert!(
            lua_gettop(L) <= LUAI_MAXSTACK as c_int,
            "lua_settop exceeded LUAI_MAXSTACK: {}",
            lua_gettop(L)
        );
        lua_settop(L, 0);

        // 3. Out-of-bounds negative/positive/extreme indices and empty-stack `luaL_ref` must never panic/underflow;
        //    `luaL_unref(L, t, 0)` must not clobber freelist head at slot 0.
        assert_eq!(lua_gettop(L), 0);
        assert_eq!(lua_type(L, -1), LUA_TNONE);
        assert_eq!(lua_type(L, -9999), LUA_TNONE);
        assert_eq!(lua_type(L, c_int::MIN), LUA_TNONE);
        assert_eq!(lua_type(L, c_int::MAX), LUA_TNONE);
        assert_eq!(luaL_ref(L, LUA_REGISTRYINDEX), LUA_REFNIL);
        lua_createtable(L, 0, 0);
        lua_pushinteger(L, 111);
        let r1 = luaL_ref(L, 1);
        assert_eq!(r1, 1);
        lua_pushinteger(L, 222);
        let r2 = luaL_ref(L, 1);
        assert_eq!(r2, 2);
        luaL_unref(L, 1, r1);
        luaL_unref(L, 1, 0); // must be ignored, preserving freelist pointing to r1!
        lua_pushinteger(L, 333);
        let r3 = luaL_ref(L, 1);
        assert_eq!(r3, r1, "luaL_unref(..., 0) corrupted freelist");
        lua_settop(L, 0);

        // 4. `luaL_checkudata` with NULL tname must fail even if registry[""] matches metatable.
        let ud = lua_newuserdata(L, 8);
        assert!(!ud.is_null());
        lua_createtable(L, 0, 0);
        lua_pushvalue(L, -1);
        lua_setfield(L, LUA_REGISTRYINDEX, c"".as_ptr());
        assert_eq!(lua_setmetatable(L, -2), 1);
        unsafe extern "C-unwind" fn check_null_tname(L: *mut lua_State) -> c_int {
            unsafe {
                let _ = luaL_checkudata(L, 1, ptr::null());
                0
            }
        }
        lua_pushcclosure(L, Some(check_null_tname), 0);
        lua_insert(L, -2);
        assert_eq!(
            lua_pcall(L, 1, 0, 0),
            LUA_ERRRUN,
            "luaL_checkudata with NULL tname must raise error"
        );
        lua_settop(L, 0);

        // 5. Invalid `math_mode` must be rejected by `luagee_set_limits` and `luagee_newstate_with_limits`.
        let mut lim: luagee_Limits = core::mem::zeroed();
        luagee_default_limits(&mut lim);
        lim.math_mode = 99;
        assert_ne!(luagee_set_limits(L, &lim), 0);
        assert!(luagee_newstate_with_limits(&lim, ptr::null()).is_null());

        // 6. Calling `lua_yield(main_L, 1)` from inside a coroutine callback must raise an error,
        //    and `lua_getstack(suspended_co, 0, ...)` from main must not expose main's frames.
        let main_addr = L as usize;
        lua_pushinteger(L, main_addr as lua_Integer);
        unsafe extern "C-unwind" fn yield_wrong_thread(L: *mut lua_State) -> c_int {
            unsafe {
                let main_L = lua_tointeger(L, lua_upvalueindex(1)) as usize as *mut lua_State;
                lua_pushinteger(L, 1);
                lua_yield(main_L, 1)
            }
        }
        lua_pushcclosure(L, Some(yield_wrong_thread), 1);
        lua_setfield(L, LUA_GLOBALSINDEX, c"bad_yield".as_ptr());

        let co = lua_newthread(L);
        assert_eq!(luaL_loadstring(co, c"return bad_yield()".as_ptr()), LUA_OK);
        assert_eq!(
            lua_resume(co, 0),
            LUA_ERRRUN,
            "lua_yield on non-current main_L must fail"
        );

        let co2 = lua_newthread(L);
        let mut ar: lua_Debug = core::mem::zeroed();
        unsafe extern "C-unwind" fn check_other_thread_stack(L: *mut lua_State) -> c_int {
            unsafe {
                let other = lua_tothread(L, 1);
                let mut ar: lua_Debug = core::mem::zeroed();
                let got = lua_getstack(other, 0, &mut ar);
                lua_pushinteger(L, got as lua_Integer);
                1
            }
        }
        lua_pushcclosure(L, Some(check_other_thread_stack), 0);
        lua_setfield(L, LUA_GLOBALSINDEX, c"check_other_stack".as_ptr());
        lua_getfield(L, LUA_GLOBALSINDEX, c"check_other_stack".as_ptr());
        lua_pushvalue(L, -2); // co2
        assert_eq!(lua_pcall(L, 1, 1, 0), LUA_OK);
        assert_eq!(
            lua_tointeger(L, -1),
            0,
            "lua_getstack on non-running thread must not report running thread's frames"
        );
        let _ = (&co2, &mut ar);
        lua_settop(L, 0);

        // 7. `lua_load` catches `lua_error` raised inside custom `lua_Reader` cleanly without aborting.
        unsafe extern "C-unwind" fn raising_reader(
            L: *mut lua_State,
            _ud: *mut c_void,
            _sz: *mut usize,
        ) -> *const c_char {
            unsafe {
                luagee_laux_error_str(L, c"reader_boom".as_ptr());
                ptr::null()
            }
        }
        assert_eq!(
            lua_load(
                L,
                Some(raising_reader),
                ptr::null_mut(),
                c"=bad_reader".as_ptr()
            ),
            LUA_ERRRUN
        );
        assert!(cstr(lua_tolstring(L, -1, ptr::null_mut())).contains("reader_boom"));
        lua_settop(L, 0);

        // 8. `sz > isize::MAX` on `luaL_loadbuffer`, `lua_pushlstring`, and `lua_newuserdata(usize::MAX)`
        //    must fail cleanly without UB or abort.
        let huge = (isize::MAX as usize) + 1;
        assert_eq!(
            luaL_loadbuffer(L, c"x".as_ptr(), huge, c"=huge".as_ptr()),
            LUA_ERRMEM
        );
        lua_settop(L, 0);

        unsafe extern "C-unwind" fn push_huge_lstring(L: *mut lua_State) -> c_int {
            unsafe {
                let huge = (isize::MAX as usize) + 1;
                lua_pushlstring(L, c"x".as_ptr(), huge);
                0
            }
        }
        assert_eq!(
            lua_cpcall(L, Some(push_huge_lstring), ptr::null_mut()),
            LUA_ERRRUN
        );
        assert!(cstr(lua_tolstring(L, -1, ptr::null_mut())).contains("string length overflow"));
        lua_settop(L, 0);

        unsafe extern "C-unwind" fn alloc_huge_ud(L: *mut lua_State) -> c_int {
            unsafe {
                let _ = lua_newuserdata(L, usize::MAX);
                0
            }
        }
        assert_eq!(
            lua_cpcall(L, Some(alloc_huge_ud), ptr::null_mut()),
            LUA_ERRMEM
        );
        lua_settop(L, 0);

        // 9. `luaL_gsub` amplification respects `limits.string_length` without unbounded allocation.
        let mut small_lim: luagee_Limits = core::mem::zeroed();
        luagee_default_limits(&mut small_lim);
        small_lim.string_length = 256;
        small_lim.module_size = 64;
        assert_eq!(luagee_set_limits(L, &small_lim), 0);

        unsafe extern "C-unwind" fn amplify_gsub(L: *mut lua_State) -> c_int {
            unsafe {
                let _ = luaL_gsub(
                    L,
                    c"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".as_ptr(),
                    c"a".as_ptr(),
                    c"bbbbbbbbbbbbbbbb".as_ptr(),
                );
                0
            }
        }
        assert_eq!(
            lua_cpcall(L, Some(amplify_gsub), ptr::null_mut()),
            LUA_ERRRUN
        );
        assert!(cstr(lua_tolstring(L, -1, ptr::null_mut())).contains("string length overflow"));
        lua_settop(L, 0);

        // 10. `luaL_loadfile` respects `limits.module_size` with bounded read.
        let big_path = std::env::temp_dir().join("luagee_capi_oversize_file.lua");
        std::fs::write(&big_path, vec![b' '; 200]).unwrap();
        let big_c = format!("{}\0", big_path.display());
        assert_eq!(
            luaL_loadfile(L, big_c.as_ptr().cast::<c_char>()),
            LUA_ERRMEM
        );
        let _ = std::fs::remove_file(&big_path);
        lua_settop(L, 0);

        // Restore default limits for remaining checks.
        luagee_default_limits(&mut small_lim);
        assert_eq!(luagee_set_limits(L, &small_lim), 0);

        // 11. `lua_pushcclosure` on a brand-new coroutine with 0 upvalues works cleanly.
        unsafe extern "C-unwind" fn ret_seven(L: *mut lua_State) -> c_int {
            unsafe {
                lua_pushinteger(L, 7);
                1
            }
        }
        let fresh_co = lua_newthread(L);
        lua_pushcclosure(fresh_co, Some(ret_seven), 0);
        assert_eq!(lua_gettop(fresh_co), 1);
        assert_eq!(lua_resume(fresh_co, 0), LUA_OK);
        assert_eq!(lua_tointeger(fresh_co, 1), 7);
        lua_settop(L, 0);

        // 12. Calling `lua_close(L)` inside a callback must be ignored (no use-after-free).
        unsafe extern "C-unwind" fn close_self_cb(L: *mut lua_State) -> c_int {
            unsafe {
                lua_close(L);
                lua_pushinteger(L, 99);
                1
            }
        }
        lua_pushcclosure(L, Some(close_self_cb), 0);
        assert_eq!(lua_pcall(L, 0, 1, 0), LUA_OK);
        assert_eq!(lua_tointeger(L, -1), 99);
        lua_settop(L, 0);
    }
}

#[test]
fn weak_tables_ephemerons_root_slots_lightuserdata_and_rekey() {
    unsafe {
        let L = luaL_newstate();
        assert!(!L.is_null());
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        // 1. Weak tables (`k`, `v`, `kv`), ephemeron chains, and unrooted cycles via Lua + `lua_gc`.
        assert_eq!(
            dostring(
                L,
                c"
                wk = setmetatable({}, { __mode = 'k' })
                wv = setmetatable({}, { __mode = 'v' })
                wkv = setmetatable({}, { __mode = 'kv' })

                -- Rooted ephemeron chain survives; unrooted cycle is collected.
                local n1, n2, n3 = { id = 1 }, { id = 2 }, { id = 3 }
                wk[n1] = n2
                wk[n2] = n3
                wk[n3] = 'tail'
                chain_head = n1
                do
                    local c1, c2 = {}, {}
                    wk[c1] = c2
                    wk[c2] = c1
                end
                wv.dead = { 'gone' }
                wkv[{ 'dead_k' }] = { 'dead_v' }
                "
            ),
            LUA_OK
        );
        lua_gc(L, LUA_GCCOLLECT, 0);
        assert_eq!(
            dostring(
                L,
                c"
                local n2 = wk[chain_head]
                local n3 = wk[n2]
                assert(n2 and n2.id == 2 and n3 and n3.id == 3 and wk[n3] == 'tail')
                local n = 0
                for _ in pairs(wk) do n = n + 1 end
                assert(n == 3, 'unrooted ephemeron cycle must be collected, got ' .. n)
                assert(wv.dead == nil and next(wkv) == nil)
                "
            ),
            LUA_OK
        );

        // 2. C-stack `root_slots` pins a table in a weak-value table across incremental & full GC,
        //    and popping it from the C stack lets GC collect it cleanly.
        lua_getfield(L, LUA_GLOBALSINDEX, c"wv".as_ptr()); // stack[1] = wv
        lua_createtable(L, 0, 0); // stack[2] = pinned_obj (rooted via Vm::root_slots)
        lua_pushinteger(L, 777);
        lua_setfield(L, -2, c"magic".as_ptr());
        lua_pushvalue(L, -1); // stack[3] = pinned_obj
        lua_setfield(L, 1, c"from_c".as_ptr()); // wv.from_c = pinned_obj; stack has [wv, pinned_obj]

        // Step GC incrementally all the way through a cycle while stack[2] roots pinned_obj.
        while lua_gc(L, LUA_GCSTEP, 2) == 0 {}
        lua_gc(L, LUA_GCCOLLECT, 0);
        lua_getfield(L, 1, c"from_c".as_ptr());
        assert_eq!(lua_type(L, -1), LUA_TTABLE);
        lua_getfield(L, -1, c"magic".as_ptr());
        assert_eq!(lua_tointeger(L, -1), 777);
        lua_settop(L, -3); // pop 2; stack still has [wv, pinned_obj]

        // Now pop pinned_obj (freeing its `root_slots` entry) and collect: wv.from_c must become nil!
        lua_settop(L, -2); // pop 1; stack has [wv]
        lua_gc(L, LUA_GCCOLLECT, 0);
        lua_getfield(L, 1, c"from_c".as_ptr());
        assert_eq!(lua_type(L, -1), LUA_TNIL);
        lua_settop(L, 0);

        // 3. `lua_pushlightuserdata` weak interning with weak tables + incremental `LUA_GCSTEP`
        //    + `luagee_set_keys` rekeying across GC phases.
        let mut marker_a: u64 = 1;
        let mut marker_b: u64 = 2;
        let ptr_a = (&raw mut marker_a).cast::<c_void>();
        let ptr_b = (&raw mut marker_b).cast::<c_void>();

        // Store ptr_a strongly in registry AND as ephemeron key in `wk`; store ptr_b ONLY in `wv`.
        lua_getfield(L, LUA_GLOBALSINDEX, c"wk".as_ptr());
        lua_pushlightuserdata(L, ptr_a);
        lua_pushvalue(L, -1);
        lua_setfield(L, LUA_REGISTRYINDEX, c"strong_light_a".as_ptr());
        lua_createtable(L, 0, 0);
        lua_pushinteger(L, 1234);
        lua_setfield(L, -2, c"val".as_ptr());
        lua_rawset(L, -3); // wk[ptr_a] = { val = 1234 }
        lua_settop(L, -2);

        lua_getfield(L, LUA_GLOBALSINDEX, c"wv".as_ptr());
        lua_pushlightuserdata(L, ptr_b);
        lua_setfield(L, -2, c"weak_light_b".as_ptr());
        lua_settop(L, -2);

        // Step incrementally while re-keying SipHash and re-pushing ptr_b mid-collection/sweeping.
        let mut step_n: u64 = 1;
        while lua_gc(L, LUA_GCSTEP, 1) == 0 {
            let keys = luagee_Keys {
                hash_k0: step_n.wrapping_mul(0x1234_5678_9abc_def1),
                hash_k1: step_n ^ 0xfedc_ba98_7654_3210,
                random_seed: step_n,
            };
            luagee_set_keys(L, &keys);
            step_n += 1;
        }
        lua_gc(L, LUA_GCCOLLECT, 0);

        // ptr_a is rooted in registry so `wk[ptr_a]` kept `{ val = 1234 }` alive and pointer equality holds!
        lua_getfield(L, LUA_GLOBALSINDEX, c"wk".as_ptr());
        lua_pushlightuserdata(L, ptr_a);
        lua_rawget(L, -2);
        assert_eq!(lua_type(L, -1), LUA_TTABLE);
        lua_getfield(L, -1, c"val".as_ptr());
        assert_eq!(lua_tointeger(L, -1), 1234);
        lua_settop(L, -4);

        // ptr_b was only weakly held and collected; pushing ptr_b again yields a fresh valid light userdata.
        lua_getfield(L, LUA_GLOBALSINDEX, c"wv".as_ptr());
        lua_getfield(L, -1, c"weak_light_b".as_ptr());
        assert_eq!(lua_type(L, -1), LUA_TNIL);
        lua_settop(L, -3);

        lua_pushlightuserdata(L, ptr_b);
        assert_eq!(lua_type(L, -1), LUA_TLIGHTUSERDATA);
        assert_eq!(lua_touserdata(L, -1), ptr_b);
        lua_pushlightuserdata(L, ptr_b);
        assert_eq!(lua_rawequal(L, -1, -2), 1);
        lua_settop(L, 0);
    }
}

#[test]
fn capi_userdata_gc_finalizers_order_errors_reentrancy_and_lua_close() {
    #[repr(C)]
    struct Tracked {
        id: i32,
        fail: i32,
        reenter: i32,
        log: *mut Vec<i32>,
    }

    unsafe extern "C-unwind" fn tracked_gc(L: *mut lua_State) -> c_int {
        unsafe {
            let ptr = lua_touserdata(L, 1) as *const Tracked;
            assert!(!ptr.is_null());
            let id = (*ptr).id;
            let fail = (*ptr).fail != 0;
            let reenter = (*ptr).reenter != 0;
            (*(*ptr).log).push(id);
            lua_getfield(L, LUA_GLOBALSINDEX, c"lua_log".as_ptr());
            if lua_type(L, -1) == LUA_TTABLE {
                let len = lua_objlen(L, -1) as c_int;
                lua_pushinteger(L, id as isize);
                lua_rawseti(L, -2, len + 1);
            }
            lua_settop(L, -2);
            if reenter {
                lua_gc(L, LUA_GCCOLLECT, 0);
            }
            if fail {
                lua_pushlstring(L, c"tracked_gc_err".as_ptr(), 14);
                lua_error(L);
            }
            0
        }
    }

    let mut log: Vec<i32> = Vec::new();
    let log_ptr: *mut Vec<i32> = &raw mut log;

    unsafe {
        let L = luaL_newstate();
        assert!(!L.is_null());
        luaL_openlibs(L);

        assert_eq!(luaL_newmetatable(L, c"TrackedMT".as_ptr()), 1);
        lua_pushcclosure(L, Some(tracked_gc), 0);
        lua_setfield(L, -2, c"__gc".as_ptr());
        lua_settop(L, -2);

        // Push helper to create Tracked userdata with Lua __gc too.
        assert_eq!(luaL_loadstring(L, c"lua_log = {}".as_ptr()), LUA_OK);
        assert_eq!(lua_pcall(L, 0, 0, 0), LUA_OK);

        // 1. Create 3 userdata via C API, pop them, and run LUA_GCCOLLECT -> LIFO [3, 2, 1].
        for id in 1..=3 {
            let p = lua_newuserdata(L, core::mem::size_of::<Tracked>()) as *mut Tracked;
            *p = Tracked {
                id,
                fail: 0,
                reenter: 0,
                log: log_ptr,
            };
            lua_getfield(L, LUA_REGISTRYINDEX, c"TrackedMT".as_ptr());
            lua_setmetatable(L, -2);
            lua_settop(L, -2);
        }
        lua_gc(L, LUA_GCCOLLECT, 0);
        assert_eq!(log, vec![3, 2, 1]);

        // 2. Reentrant LUA_GCCOLLECT inside C __gc finalizer.
        log.clear();
        for (id, reenter) in [(10, 0), (20, 1)] {
            let p = lua_newuserdata(L, core::mem::size_of::<Tracked>()) as *mut Tracked;
            *p = Tracked {
                id,
                fail: 0,
                reenter,
                log: log_ptr,
            };
            lua_getfield(L, LUA_REGISTRYINDEX, c"TrackedMT".as_ptr());
            lua_setmetatable(L, -2);
            lua_settop(L, -2);
        }
        lua_gc(L, LUA_GCCOLLECT, 0);
        assert_eq!(log, vec![20, 10]);

        // 3. LUA_GCSTEP drains finalizers one-by-one and returns 1 when finished.
        log.clear();
        for id in 101..=103 {
            let p = lua_newuserdata(L, core::mem::size_of::<Tracked>()) as *mut Tracked;
            *p = Tracked {
                id,
                fail: 0,
                reenter: 0,
                log: log_ptr,
            };
            lua_getfield(L, LUA_REGISTRYINDEX, c"TrackedMT".as_ptr());
            lua_setmetatable(L, -2);
            lua_settop(L, -2);
        }
        let mut steps = 0;
        while lua_gc(L, LUA_GCSTEP, 2) == 0 {
            steps += 1;
            assert!(steps < 5000, "LUA_GCSTEP must terminate");
        }
        assert_eq!(log, vec![103, 102, 101]);

        // 4. Lua __gc function attached to lua_newuserdata runs on GC and on lua_close.
        assert_eq!(
            luaL_loadstring(L, c"lua_ud_closed = {}; function make_lua_gc(id) return function(o) lua_ud_closed[#lua_ud_closed+1] = id end end".as_ptr()),
            LUA_OK
        );
        assert_eq!(lua_pcall(L, 0, 0, 0), LUA_OK);
        let _ = lua_newuserdata(L, 16);
        lua_createtable(L, 0, 1);
        lua_getfield(L, LUA_GLOBALSINDEX, c"make_lua_gc".as_ptr());
        lua_pushinteger(L, 77);
        assert_eq!(lua_pcall(L, 1, 1, 0), LUA_OK);
        lua_setfield(L, -2, c"__gc".as_ptr());
        lua_setmetatable(L, -2);
        lua_settop(L, -2);
        lua_gc(L, LUA_GCCOLLECT, 0);
        assert_eq!(
            luaL_loadstring(
                L,
                c"assert(#lua_ud_closed == 1 and lua_ud_closed[1] == 77)".as_ptr()
            ),
            LUA_OK
        );
        assert_eq!(lua_pcall(L, 0, 0, 0), LUA_OK);

        // 5. Live userdata (including one that calls lua_error) all run in LIFO order on lua_close!
        log.clear();
        lua_createtable(L, 3, 0);
        for (idx, (id, fail)) in [(1000, 0), (2000, 1), (3000, 0)].into_iter().enumerate() {
            let p = lua_newuserdata(L, core::mem::size_of::<Tracked>()) as *mut Tracked;
            *p = Tracked {
                id,
                fail,
                reenter: 0,
                log: log_ptr,
            };
            lua_getfield(L, LUA_REGISTRYINDEX, c"TrackedMT".as_ptr());
            lua_setmetatable(L, -2);
            lua_rawseti(L, -2, (idx + 1) as c_int);
        }
        lua_setfield(L, LUA_GLOBALSINDEX, c"keep_for_close".as_ptr());

        lua_close(L);
    }
    assert_eq!(log, vec![3000, 2000, 1000]);

    // 6. Hostile infinite-loop __gc during lua_close terminates cleanly under fuel bound.
    unsafe {
        let mut lim = core::mem::zeroed::<luagee_Limits>();
        luagee_default_limits(&raw mut lim);
        lim.fuel_per_call = 4_000;
        lim.fuel_per_tick = 8_000;
        let keys = luagee_Keys {
            hash_k0: 11,
            hash_k1: 22,
            random_seed: 33,
        };
        let L = luagee_newstate_with_limits(&raw const lim, &raw const keys);
        assert!(!L.is_null());
        luaL_openlibs(L);
        assert_eq!(
            luaL_loadstring(
                L,
                c"hold = newproxy(true); getmetatable(hold).__gc = function() while true do end end"
                    .as_ptr()
            ),
            LUA_OK
        );
        assert_eq!(lua_pcall(L, 0, 0, 0), LUA_OK);
        lua_close(L);
    }
}

#[test]
fn capi_gc_step_drains_pending_finalizers_without_restarting_gc_cycles() {
    use core::sync::atomic::{AtomicUsize, Ordering};

    unsafe extern "C-unwind" fn count_gc(L: *mut lua_State) -> c_int {
        unsafe {
            let ptr = lua_touserdata(L, 1) as *const *const AtomicUsize;
            assert!(!ptr.is_null());
            (*(*ptr)).fetch_add(1, Ordering::SeqCst);
            0
        }
    }

    let fired = AtomicUsize::new(0);
    let fired_ptr: *const AtomicUsize = &raw const fired;

    unsafe {
        let L = luaL_newstate();
        assert!(!L.is_null());
        luaL_openlibs(L);

        // Allocate a non-trivial live heap so each full mark+sweep cycle takes many `data=1` steps.
        assert_eq!(
            luaL_loadstring(
                L,
                c"big = {}; for i = 1, 2000 do big[i] = { i, 's' .. i } end".as_ptr()
            ),
            LUA_OK
        );
        assert_eq!(lua_pcall(L, 0, 0, 0), LUA_OK);

        assert_eq!(luaL_newmetatable(L, c"StepCountMT".as_ptr()), 1);
        lua_pushcclosure(L, Some(count_gc), 0);
        lua_setfield(L, -2, c"__gc".as_ptr());
        lua_settop(L, -2);

        // Create 10 dead userdata with `__gc`.
        for _ in 0..10 {
            let p = lua_newuserdata(L, core::mem::size_of::<*const AtomicUsize>())
                as *mut *const AtomicUsize;
            *p = fired_ptr;
            lua_getfield(L, LUA_REGISTRYINDEX, c"StepCountMT".as_ptr());
            lua_setmetatable(L, -2);
            lua_settop(L, -2);
        }

        // Advance `LUA_GCSTEP(1)` until the sweep finishes and the first finalizer runs.
        let fuel_before = luagee_fuel_used(L);
        assert_eq!(lua_gc(L, LUA_GCSTEP, 1), 0);
        assert_eq!(
            luagee_fuel_used(L),
            fuel_before,
            "host GC work is unmetered"
        );
        assert_eq!(fired.load(Ordering::SeqCst), 0);
        let mut sweep_steps = 1usize;
        while fired.load(Ordering::SeqCst) == 0 {
            let done = lua_gc(L, LUA_GCSTEP, 1);
            assert_eq!(done, 0, "cycle cannot be done while 10 finalizers remain");
            sweep_steps += 1;
            assert!(sweep_steps < 10_000);
        }
        assert!(
            sweep_steps > 5,
            "heap must take multiple steps to sweep (got {sweep_steps})"
        );
        assert_eq!(fired.load(Ordering::SeqCst), 1);

        // Draining the remaining 9 pending finalizers MUST take exactly 9 steps (1 per finalizer),
        // NOT 9 fresh mark-and-sweep cycles!
        let mut drain_steps = 0usize;
        loop {
            let done = lua_gc(L, LUA_GCSTEP, 1);
            drain_steps += 1;
            if done != 0 {
                break;
            }
            assert!(drain_steps < 10_000);
        }
        assert_eq!(fired.load(Ordering::SeqCst), 10);
        assert_eq!(
            drain_steps, 9,
            "remaining 9 finalizers must drain in 9 steps, not {drain_steps} (restarting GC cycles)"
        );

        lua_close(L);
    }
}

#[test]
fn capi_gc_step_inside_callback_drains_finalizers_on_the_next_step() {
    unsafe extern "C-unwind" fn record_finalizer(L: *mut lua_State) -> c_int {
        unsafe {
            lua_pushboolean(L, 1);
            lua_setfield(L, LUA_GLOBALSINDEX, c"finalized".as_ptr());
        }
        0
    }

    unsafe extern "C-unwind" fn step_inside_callback(L: *mut lua_State) -> c_int {
        unsafe {
            assert!(!lua_newuserdata(L, 0).is_null());
            lua_createtable(L, 0, 1);
            lua_pushcclosure(L, Some(record_finalizer), 0);
            lua_setfield(L, -2, c"__gc".as_ptr());
            assert_eq!(lua_setmetatable(L, -2), 1);
            assert!(!lua_newuserdata(L, 8 * 1024).is_null());
            // Finish any collection that started while the fixtures were still rooted.
            assert_eq!(lua_gc(L, LUA_GCCOLLECT, 0), 0);
            lua_settop(L, 0);

            // The collector publishes reclaimed bytes at the end of sweep.
            let memory_before = luagee_memory_used(L);
            let mut steps = 0;
            while luagee_memory_used(L) + 4 * 1024 >= memory_before {
                assert_eq!(lua_gc(L, LUA_GCSTEP, c_int::MAX), 0, "step {steps}");
                lua_getfield(L, LUA_GLOBALSINDEX, c"finalized".as_ptr());
                assert_eq!(lua_type(L, -1), LUA_TNIL);
                lua_settop(L, 0);
                steps += 1;
                assert!(steps < 32, "sweep must reclaim the unreachable payload");
            }

            assert_eq!(lua_gc(L, LUA_GCSTEP, 1), 1);
            lua_getfield(L, LUA_GLOBALSINDEX, c"finalized".as_ptr());
            assert_eq!(lua_toboolean(L, -1), 1);
            0
        }
    }

    unsafe {
        let L = luaL_newstate();
        assert!(!L.is_null());
        let _guard = StateGuard(L);
        lua_pushcclosure(L, Some(step_inside_callback), 0);
        assert_eq!(lua_pcall(L, 0, 0, 0), LUA_OK);
    }
}

unsafe extern "C-unwind" fn capi_call_arg(L: *mut lua_State) -> c_int {
    unsafe {
        lua_call(L, 0, 1);
        1
    }
}

#[test]
fn capi_yield_through_metamethods_and_reject_across_c_callback() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        // Register a C function that calls its Lua function argument via `lua_call`.
        lua_pushcclosure(L, Some(capi_call_arg), 0);
        lua_setfield(L, LUA_GLOBALSINDEX, c"c_invoke".as_ptr());

        // 1. Yielding through Lua metamethods + stdlib continuations works via `lua_resume`.
        let co = lua_newthread(L);
        assert!(!co.is_null());
        let src = c"
            local t = setmetatable({v = 10}, {
                __add = function(a, b) return a.v + b + coroutine.yield('mm_add') end,
            })
            local ok, v = pcall(function() return t + 5 end)
            assert(ok)
            return v
        ";
        assert_eq!(luaL_loadstring(co, src.as_ptr()), LUA_OK);
        assert_eq!(lua_resume(co, 0), LUA_YIELD);
        assert_eq!(cstr(lua_tolstring(co, -1, ptr::null_mut())), "mm_add");
        lua_settop(co, 0);
        lua_pushinteger(co, 27);
        assert_eq!(lua_resume(co, 1), LUA_OK);
        assert_eq!(lua_tointeger(co, -1), 42);
        lua_settop(L, 0);

        // 2. Yielding inside a C function calling back into Lua via `lua_call` MUST be rejected
        //    with "attempt to yield across metamethod/C-call boundary".
        let co2 = lua_newthread(L);
        assert!(!co2.is_null());
        let bad = c"
            return c_invoke(function()
                assert(not coroutine.isyieldable())
                coroutine.yield('across_c')
            end)
        ";
        assert_eq!(luaL_loadstring(co2, bad.as_ptr()), LUA_OK);
        assert_eq!(lua_resume(co2, 0), LUA_ERRRUN);
        let msg = cstr(lua_tolstring(co2, -1, ptr::null_mut()));
        assert!(
            msg.contains("attempt to yield across metamethod/C-call boundary"),
            "unexpected C-boundary error: {msg}"
        );
    }
}

#[test]
fn lua_close_reentrancy_in_cpcall_reader_and_atpanic_is_safe() {
    // Subprocess helper mode for `unprotected_panic` abort tests.
    if let Ok(mode) = std::env::var("LUAGEE_CAPI_PANIC_SUBTEST") {
        unsafe extern "C-unwind" fn closing_panic(L: *mut lua_State) -> c_int {
            unsafe { lua_close(L) };
            0
        }
        unsafe extern "C-unwind" fn rethrow_panic(L: *mut lua_State) -> c_int {
            eprintln!("RETHROW_PANIC_ENTERED");
            unsafe {
                lua_pushstring(L, c"again".as_ptr());
                lua_error(L)
            }
        }
        unsafe {
            let L = luaL_newstate();
            if mode == "close_in_atpanic" {
                lua_atpanic(L, Some(closing_panic));
            } else if mode == "panic_rethrow" {
                lua_atpanic(L, Some(rethrow_panic));
            }
            lua_pushstring(L, c"boom".as_ptr());
            lua_error(L);
        }
    }

    // 1. `lua_close(L)` inside `lua_cpcall` must be refused cleanly (no UAF).
    unsafe extern "C-unwind" fn close_in_cpcall(L: *mut lua_State) -> c_int {
        unsafe { lua_close(L) };
        0
    }
    unsafe {
        let L = luaL_newstate();
        assert!(!L.is_null());
        assert_eq!(
            lua_cpcall(L, Some(close_in_cpcall), ptr::null_mut()),
            LUA_OK
        );
        assert_eq!(dostring(L, c"return 1 + 2"), LUA_OK);
        assert_eq!(lua_tointeger(L, -1), 3);
        lua_close(L);
    }

    // 2. `lua_close(L)` inside `lua_load` (`lua_Reader`) must be refused cleanly (no UAF).
    unsafe extern "C-unwind" fn closing_reader(
        L: *mut lua_State,
        ud: *mut c_void,
        sz: *mut usize,
    ) -> *const c_char {
        unsafe {
            let done = ud.cast::<bool>();
            if *done {
                *sz = 0;
                return ptr::null();
            }
            *done = true;
            lua_close(L);
            let src = b"return 42";
            *sz = src.len();
            src.as_ptr().cast::<c_char>()
        }
    }
    unsafe {
        let L = luaL_newstate();
        assert!(!L.is_null());
        let mut done = false;
        assert_eq!(
            lua_load(
                L,
                Some(closing_reader),
                ptr::addr_of_mut!(done).cast::<c_void>(),
                c"=close_reader".as_ptr()
            ),
            LUA_OK
        );
        assert_eq!(lua_pcall(L, 0, 1, 0), LUA_OK);
        assert_eq!(lua_tointeger(L, -1), 42);
        lua_close(L);
    }

    // 3. `lua_close(L)` inside `lua_atpanic` must not UAF; prints `(boom)` and aborts cleanly.
    let exe = std::env::current_exe().expect("test binary path");
    let out_close = std::process::Command::new(&exe)
        .arg("--exact")
        .arg("lua_close_reentrancy_in_cpcall_reader_and_atpanic_is_safe")
        .arg("--nocapture")
        .env("LUAGEE_CAPI_PANIC_SUBTEST", "close_in_atpanic")
        .output()
        .expect("spawn close_in_atpanic subtest");
    assert!(!out_close.status.success());
    let stderr_close = String::from_utf8_lossy(&out_close.stderr);
    assert!(
        stderr_close.contains("PANIC: unprotected error in call to Lua API (boom)"),
        "unexpected stderr for close_in_atpanic: {stderr_close}"
    );

    // 4. `lua_error` inside `lua_atpanic` must abort immediately on re-entry without infinite recursion.
    let out_rethrow = std::process::Command::new(&exe)
        .arg("--exact")
        .arg("lua_close_reentrancy_in_cpcall_reader_and_atpanic_is_safe")
        .arg("--nocapture")
        .env("LUAGEE_CAPI_PANIC_SUBTEST", "panic_rethrow")
        .output()
        .expect("spawn panic_rethrow subtest");
    assert!(!out_rethrow.status.success());
    let stderr_rethrow = String::from_utf8_lossy(&out_rethrow.stderr);
    assert_eq!(
        stderr_rethrow.matches("RETHROW_PANIC_ENTERED").count(),
        1,
        "panic handler must run at most once before aborting: {stderr_rethrow}"
    );
    assert!(
        stderr_rethrow.contains("PANIC: recursive error in panic handler"),
        "expected recursive panic diagnostic: {stderr_rethrow}"
    );
}

#[test]
fn pushfstring_and_lerror_abi_format_and_bounds() {
    unsafe {
        let mut lim: luagee_Limits = core::mem::zeroed();
        luagee_default_limits(&mut lim);
        lim.string_length = 128;
        lim.memory = 256 * 1024;

        let L = luagee_newstate_with_limits(&lim, ptr::null());
        assert!(!L.is_null());
        let _guard = StateGuard(L);

        // Exact Lua number formatting (`%f` -> `"42"`, NOT `"42.000000"`), `%d`, `%c`, `%%`, `%s(NULL)`, `%n` inert.
        let mut written: c_int = 0;
        let s = lua_pushfstring(
            L,
            c"f=%f d=%d c=%c pct=%% null=%s lit=%n%x%5.2f tail%".as_ptr(),
            42.0_f64,
            -9_i32,
            b'Z' as c_int,
            ptr::null::<c_char>(),
            ptr::addr_of_mut!(written),
        );
        assert_eq!(written, 0, "%n must never write memory");
        assert_eq!(
            cstr(s),
            "f=42 d=-9 c=Z pct=% null=(null) lit=%n%x%5.2f tail%"
        );
        lua_settop(L, 0);

        // `Limits::string_length` enforced cleanly in `lua_pushfstring` (catches overflow via `lua_cpcall`).
        unsafe extern "C-unwind" fn push_too_long(L: *mut lua_State) -> c_int {
            let big = vec![b'x'; 200];
            let mut cbig = big;
            cbig.push(0);
            unsafe {
                let _ = lua_pushfstring(L, c"%s".as_ptr(), cbig.as_ptr().cast::<c_char>());
            }
            0
        }
        assert_eq!(
            lua_cpcall(L, Some(push_too_long), ptr::null_mut()),
            LUA_ERRRUN
        );
        assert!(cstr(lua_tolstring(L, -1, ptr::null_mut())).contains("string length overflow"));
        lua_settop(L, 0);

        // `Limits::memory` enforced cleanly in `lua_pushfstring` (when string_length > memory).
        lim.string_length = 1024 * 1024;
        assert_eq!(luagee_set_limits(L, &lim), 0);
        unsafe extern "C-unwind" fn push_over_mem(L: *mut lua_State) -> c_int {
            let mut big = vec![b'm'; 400_000];
            big.push(0);
            unsafe {
                let _ = lua_pushfstring(L, c"%s".as_ptr(), big.as_ptr().cast::<c_char>());
            }
            0
        }
        assert_eq!(
            lua_cpcall(L, Some(push_over_mem), ptr::null_mut()),
            LUA_ERRMEM
        );
        assert_eq!(
            cstr(lua_tolstring(L, -1, ptr::null_mut())),
            "not enough memory"
        );
        lua_settop(L, 0);

        // `luaL_error` formats >4 KiB message without truncation and uses Lua `%f` formatting.
        unsafe extern "C-unwind" fn raise_long_err(L: *mut lua_State) -> c_int {
            let mut big = vec![b'e'; 9_999];
            big.push(0);
            unsafe {
                luaL_error(
                    L,
                    c"val=%f:%s".as_ptr(),
                    42.0_f64,
                    big.as_ptr().cast::<c_char>(),
                )
            }
        }
        assert_eq!(
            lua_cpcall(L, Some(raise_long_err), ptr::null_mut()),
            LUA_ERRRUN
        );
        let mut len: usize = 0;
        let ptr_err = lua_tolstring(L, -1, &mut len);
        assert!(len >= 9_999 + 7, "expected >= 10006 bytes, got {len}");
        assert!(cstr(ptr_err).contains("val=42:eeee"));
    }
}

#[test]
fn bounded_stack_memory_native_depth_and_yield_in_cpcall() {
    unsafe {
        let mut lim: luagee_Limits = core::mem::zeroed();
        luagee_default_limits(&mut lim);
        lim.memory = 256 * 1024;
        let L = luagee_newstate_with_limits(&lim, ptr::null());
        assert!(!L.is_null());
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        // 1. `lua_pcall(L, 0, 500_000, 0)` must be rejected (`LUA_ERRMEM`) without exceeding `LUAI_MAXSTACK`.
        unsafe extern "C-unwind" fn noop(_L: *mut lua_State) -> c_int {
            0
        }
        lua_pushcclosure(L, Some(noop), 0);
        assert_eq!(lua_pcall(L, 0, 500_000, 0), LUA_ERRMEM);
        assert_eq!(lua_gettop(L), 1);
        assert_eq!(
            cstr(lua_tolstring(L, -1, ptr::null_mut())),
            "not enough memory"
        );
        lua_settop(L, 0);

        // 2. `lua_pcall(L, 0, 50_000, 0)` (<= LUAI_MAXSTACK) still enforces `Limits::memory` (256 KiB).
        lua_pushcclosure(L, Some(noop), 0);
        assert_eq!(lua_pcall(L, 0, 50_000, 0), LUA_ERRMEM);
        assert_eq!(lua_gettop(L), 1);
        lua_settop(L, 0);

        // 3. `lua_settop(L, 100_000)` is bounded by both `LUAI_MAXSTACK` and `Limits::memory`.
        lua_settop(L, 100_000);
        assert!(
            lua_gettop(L) < 20_000,
            "settop must respect 256 KiB memory cap"
        );
        lua_settop(L, 0);

        // 4. Unbounded `lua_cpcall` recursion stops cleanly at `MAX_C_CALL_DEPTH` (200) with C stack overflow.
        unsafe extern "C-unwind" fn cpcall_recurse(L: *mut lua_State) -> c_int {
            let depth = unsafe { lua_touserdata(L, 1).cast::<u32>() };
            unsafe { *depth += 1 };
            if unsafe { *depth } < 10_000 {
                let st = unsafe { lua_cpcall(L, Some(cpcall_recurse), depth.cast::<c_void>()) };
                if st != LUA_OK {
                    unsafe { lua_error(L) };
                }
            }
            0
        }
        let mut depth: u32 = 0;
        let st = lua_cpcall(
            L,
            Some(cpcall_recurse),
            ptr::addr_of_mut!(depth).cast::<c_void>(),
        );
        assert_eq!(st, LUA_ERRRUN);
        assert!(
            depth <= 200,
            "cpcall recursion must stop at <= 200, reached {depth}"
        );
        assert!(cstr(lua_tolstring(L, -1, ptr::null_mut())).contains("C stack overflow"));
        lua_settop(L, 0);

        // 5. Unbounded `lua_load` reader recursion stops cleanly at `MAX_C_CALL_DEPTH` (200).
        unsafe extern "C-unwind" fn recursive_reader(
            L: *mut lua_State,
            ud: *mut c_void,
            sz: *mut usize,
        ) -> *const c_char {
            let depth = ud.cast::<u32>();
            unsafe { *depth += 1 };
            if unsafe { *depth } < 10_000 {
                let st = unsafe { lua_load(L, Some(recursive_reader), ud, c"=rec".as_ptr()) };
                if st != LUA_OK {
                    unsafe { lua_error(L) };
                }
            }
            unsafe { *sz = 0 };
            ptr::null()
        }
        let mut rdepth: u32 = 0;
        let rst = lua_load(
            L,
            Some(recursive_reader),
            ptr::addr_of_mut!(rdepth).cast::<c_void>(),
            c"=rec".as_ptr(),
        );
        assert_eq!(rst, LUA_ERRRUN);
        assert!(
            rdepth <= 200,
            "lua_load recursion must stop at <= 200, reached {rdepth}"
        );
        assert!(cstr(lua_tolstring(L, -1, ptr::null_mut())).contains("C stack overflow"));
        lua_settop(L, 0);

        // 6. `lua_yield` inside `lua_cpcall` must raise a C-boundary error instead of returning LUA_OK!
        unsafe extern "C-unwind" fn yield_in_cpcall_cb(L: *mut lua_State) -> c_int {
            unsafe {
                lua_pushstring(L, c"payload".as_ptr());
                lua_yield(L, 1)
            }
        }
        unsafe extern "C-unwind" fn run_cpcall_in_co(L: *mut lua_State) -> c_int {
            unsafe {
                let st = lua_cpcall(L, Some(yield_in_cpcall_cb), ptr::null_mut());
                lua_pushinteger(L, st as lua_Integer);
                lua_gettop(L)
            }
        }
        lua_pushcclosure(L, Some(run_cpcall_in_co), 0);
        lua_setfield(L, LUA_GLOBALSINDEX, c"run_cpcall_in_co".as_ptr());
        assert_eq!(
            dostring(
                L,
                c"
                local co = coroutine.create(function()
                    local err, st = run_cpcall_in_co()
                    return 'after', st, err
                end)
                local ok, tag, st, err = coroutine.resume(co)
                assert(ok == true and tag == 'after' and st == 2, tostring(ok)..','..tostring(tag)..','..tostring(st))
                assert(tostring(err):find('attempt to yield across metamethod/C-call boundary', 1, true), tostring(err))
                assert(coroutine.status(co) == 'dead')
                "
            ),
            LUA_OK
        );
        lua_settop(L, 0);

        // 7. Nested coroutine resumed from inside `lua_cpcall` can still legally yield on itself.
        unsafe extern "C-unwind" fn co_cyield(L: *mut lua_State) -> c_int {
            unsafe {
                lua_pushinteger(L, 77);
                lua_yield(L, 1)
            }
        }
        unsafe extern "C-unwind" fn cpcall_resume_other(L: *mut lua_State) -> c_int {
            unsafe {
                let co = lua_newthread(L);
                lua_pushcclosure(co, Some(co_cyield), 0);
                let st = lua_resume(co, 0);
                assert_eq!(st, LUA_YIELD);
                assert_eq!(lua_tointeger(co, 1), 77);
                0
            }
        }
        assert_eq!(
            lua_cpcall(L, Some(cpcall_resume_other), ptr::null_mut()),
            LUA_OK
        );
    }
}

#[test]
fn tolstring_lifetime_findtable_copy_and_safe_thread_pruning() {
    unsafe {
        let L = luaL_newstate();
        assert!(!L.is_null());
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        // 1. `lua_tolstring` pointer stays valid after `lua_pop` while string remains anchored in Lua.
        assert_eq!(
            dostring(L, c"cfg = { name = string.rep('x', 40) .. 'END' }"),
            LUA_OK
        );
        lua_getfield(L, LUA_GLOBALSINDEX, c"cfg".as_ptr());
        lua_getfield(L, -1, c"name".as_ptr());
        let mut len: usize = 0;
        let ptr_s = lua_tolstring(L, -1, &mut len);
        assert_eq!(len, 43);
        lua_settop(L, -3); // pop both `name` and `cfg`
        assert_eq!(cstr(ptr_s), format!("{}END", "x".repeat(40)));

        // 2. `luaL_checklstring` argument pointer survives `lua_settop(L, 0)` inside C callback.
        unsafe extern "C-unwind" fn checkstring_then_settop(L: *mut lua_State) -> c_int {
            unsafe {
                let mut n: usize = 0;
                let s = luaL_checklstring(L, 1, &mut n);
                lua_settop(L, 0);
                let slice = core::slice::from_raw_parts(s.cast::<u8>(), n);
                assert_eq!(slice.len(), 64);
                assert!(slice.iter().all(|&b| b == b'y'));
                lua_pushinteger(L, n as lua_Integer);
                1
            }
        }
        lua_pushcclosure(L, Some(checkstring_then_settop), 0);
        lua_setfield(L, LUA_GLOBALSINDEX, c"check_settop".as_ptr());
        assert_eq!(
            dostring(
                L,
                c"local s = string.rep('y', 64); assert(check_settop(s) == 64)"
            ),
            LUA_OK
        );

        // 3. `lua_tolstring` pointer survives `lua_remove` below, `lua_insert`, and stack growth.
        lua_pushstring(L, c"below".as_ptr());
        lua_pushstring(L, c"keepme-0123456789".as_ptr());
        let s_keep = lua_tolstring(L, -1, ptr::null_mut());
        lua_remove(L, 1);
        lua_insert(L, 1);
        lua_settop(L, 1000);
        lua_settop(L, 1);
        assert_eq!(cstr(s_keep), "keepme-0123456789");
        lua_settop(L, 0);

        // 4. `luaL_findtable` with `fname` pointing to `lua_tostring(L, -1)` does not alias across mutations.
        lua_pushstring(L, c"nested.alpha.beta".as_ptr());
        let fname = lua_tolstring(L, -1, ptr::null_mut());
        let conflict = luaL_findtable(L, LUA_GLOBALSINDEX, fname, 0);
        assert!(conflict.is_null());
        assert_eq!(lua_type(L, -1), LUA_TTABLE);
        lua_pushinteger(L, 123);
        lua_setfield(L, -2, c"ok".as_ptr());
        lua_settop(L, 0);
        assert_eq!(dostring(L, c"assert(nested.alpha.beta.ok == 123)"), LUA_OK);

        // Also test conflict path returns exact pointer inside caller's `fname`.
        assert_eq!(dostring(L, c"nested.alpha.blocker = 99"), LUA_OK);
        let conflict_path = c"nested.alpha.blocker.leaf";
        let conflict_ptr = luaL_findtable(L, LUA_GLOBALSINDEX, conflict_path.as_ptr(), 0);
        assert!(!conflict_ptr.is_null());
        assert_eq!(cstr(conflict_ptr), "blocker.leaf");

        // 5. `str_cstrs` prunes collected strings on GC instead of leaking unbounded memory.
        {
            let mut lim: luagee_Limits = core::mem::zeroed();
            luagee_default_limits(&mut lim);
            lim.memory = 512 * 1024;
            let l_mem = luagee_newstate_with_limits(&lim, ptr::null());
            assert!(!l_mem.is_null());
            let _g = StateGuard(l_mem);
            for i in 0..400 {
                let s = format!("ephemeral-{i:04}-{}", "z".repeat(4000));
                lua_pushlstring(l_mem, s.as_ptr().cast::<c_char>(), s.len());
                let p = lua_tolstring(l_mem, -1, ptr::null_mut());
                assert!(!p.is_null());
                lua_settop(l_mem, 0);
            }
            lua_gc(l_mem, LUA_GCCOLLECT, 0);
        }

        // 6. `prune_dead_threads` never frees the active/resumed coroutine even if unreferenced on main stack.
        unsafe extern "C-unwind" fn co_prune_stress(co: *mut lua_State) -> c_int {
            unsafe {
                for _ in 0..300 {
                    let _ = lua_newthread(co);
                    lua_settop(co, -2);
                }
                lua_gc(co, LUA_GCCOLLECT, 0);
                for _ in 0..300 {
                    let _ = lua_newthread(co);
                    lua_settop(co, -2);
                }
                lua_pushstring(co, c"co_ok".as_ptr());
                1
            }
        }
        let co = lua_newthread(L);
        assert!(!co.is_null());
        lua_settop(L, -2); // unreference coroutine from main stack
        lua_pushcclosure(co, Some(co_prune_stress), 0);
        assert_eq!(lua_resume(co, 0), LUA_OK);
        assert_eq!(cstr(lua_tolstring(co, -1, ptr::null_mut())), "co_ok");
    }
}

#[test]
fn p1_conformance_openlib_abs_index_loaded_limit_msgs_and_pcall_errfunc() {
    unsafe {
        let L = luaL_newstate();
        assert!(!L.is_null());
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        // 1. `luaL_openlib` caps `nup <= 255` and never collides with `LUA_GLOBALSINDEX`.
        unsafe extern "C-unwind" fn dummy_fn(_L: *mut lua_State) -> c_int {
            0
        }
        unsafe extern "C-unwind" fn openlib_huge_nup(L: *mut lua_State) -> c_int {
            let regs = [
                luaL_Reg {
                    name: c"pwned_global".as_ptr(),
                    func: Some(dummy_fn),
                },
                luaL_Reg {
                    name: ptr::null(),
                    func: None,
                },
            ];
            unsafe {
                lua_createtable(L, 0, 0);
                luaL_openlib(L, ptr::null(), regs.as_ptr(), 10_000);
            }
            0
        }
        assert_eq!(
            lua_cpcall(L, Some(openlib_huge_nup), ptr::null_mut()),
            LUA_ERRRUN
        );
        assert!(cstr(lua_tolstring(L, -1, ptr::null_mut())).contains("too many upvalues"));
        lua_getfield(L, LUA_GLOBALSINDEX, c"pwned_global".as_ptr());
        assert_eq!(lua_type(L, -1), LUA_TNIL);
        lua_settop(L, 0);

        // Also check `lua_pushcclosure` rejects `n > 255`.
        unsafe extern "C-unwind" fn closure_huge_nup(L: *mut lua_State) -> c_int {
            unsafe {
                lua_pushcclosure(L, Some(dummy_fn), 256);
            }
            0
        }
        assert_eq!(
            lua_cpcall(L, Some(closure_huge_nup), ptr::null_mut()),
            LUA_ERRRUN
        );
        assert!(cstr(lua_tolstring(L, -1, ptr::null_mut())).contains("too many upvalues"));
        lua_settop(L, 0);

        // 2. `abs_index`: out-of-range negative index `-5` with `top == 2` must NOT alias slot 1.
        lua_createtable(L, 0, 0);
        lua_pushstring(L, c"secret_val".as_ptr());
        let bad_ref = luaL_ref(L, -5);
        assert_eq!(bad_ref, LUA_NOREF);
        lua_rawgeti(L, 1, 1);
        assert_eq!(lua_type(L, -1), LUA_TNIL);
        lua_settop(L, 0);

        // 3. `registry["_LOADED"]` is bound directly to `package.loaded` so `luaL_register` works with `require`.
        let mylib_regs = [
            luaL_Reg {
                name: c"ping".as_ptr(),
                func: Some(dummy_fn),
            },
            luaL_Reg {
                name: ptr::null(),
                func: None,
            },
        ];
        luaL_register(L, c"mylib".as_ptr(), mylib_regs.as_ptr());
        lua_settop(L, -2);
        assert_eq!(
            dostring(
                L,
                c"local m = require('mylib'); assert(type(m) == 'table' and m == mylib and package.loaded.mylib == mylib)"
            ),
            LUA_OK
        );
        lua_getfield(L, LUA_REGISTRYINDEX, c"_LOADED".as_ptr());
        lua_getfield(L, LUA_GLOBALSINDEX, c"package".as_ptr());
        lua_getfield(L, -1, c"loaded".as_ptr());
        assert_eq!(lua_rawequal(L, -1, -3), 1);
        lua_settop(L, 0);

        // Also verify order: `luaL_register` BEFORE `luaopen_package` migrates into `package.loaded`!
        {
            let L2 = luaL_newstate();
            assert!(!L2.is_null());
            let _g2 = StateGuard(L2);
            luaL_register(L2, c"earlymod".as_ptr(), mylib_regs.as_ptr());
            lua_settop(L2, 0);
            luaL_openlibs(L2);
            assert_eq!(
                dostring(
                    L2,
                    c"local m = require('earlymod'); assert(type(m) == 'table' and m == earlymod and package.loaded.earlymod == earlymod)"
                ),
                LUA_OK
            );
            lua_getfield(L2, LUA_REGISTRYINDEX, c"_LOADED".as_ptr());
            lua_getfield(L2, LUA_GLOBALSINDEX, c"package".as_ptr());
            lua_getfield(L2, -1, c"loaded".as_ptr());
            assert_eq!(lua_rawequal(L2, -1, -3), 1);
        }

        // 4. `lua_pcall` with `errfunc != 0` pointing to `nil` or non-callable returns `LUA_ERRERR`
        //    with `"error in error handling"` (while succeeding calls with `nil` errfunc still return `LUA_OK`).
        unsafe extern "C-unwind" fn err_cfn(L: *mut lua_State) -> c_int {
            unsafe {
                lua_pushstring(L, c"boom".as_ptr());
                lua_error(L)
            }
        }
        lua_pushnil(L);
        lua_pushcclosure(L, Some(err_cfn), 0);
        assert_eq!(lua_pcall(L, 0, 0, 1), LUA_ERRERR);
        assert_eq!(
            cstr(lua_tolstring(L, -1, ptr::null_mut())),
            "error in error handling"
        );
        lua_settop(L, 0);

        lua_pushnumber(L, 3.0);
        lua_pushcclosure(L, Some(err_cfn), 0);
        assert_eq!(lua_pcall(L, 0, 0, 1), LUA_ERRERR);
        assert_eq!(
            cstr(lua_tolstring(L, -1, ptr::null_mut())),
            "error in error handling"
        );
        lua_settop(L, 0);

        // Non-erroring call with `errfunc` pointing to `nil` succeeds normally (`LUA_OK`).
        lua_pushnil(L);
        lua_pushcclosure(L, Some(dummy_fn), 0);
        assert_eq!(lua_pcall(L, 0, 0, 1), LUA_OK);
        lua_settop(L, 0);

        // 5. Fuel exhaustion inside a C callback reports the fuel limit message, NOT `"not enough memory"`!
        {
            let mut lim: luagee_Limits = core::mem::zeroed();
            luagee_default_limits(&mut lim);
            lim.fuel_per_call = 500;
            lim.fuel_per_tick = 500;
            let Lf = luagee_newstate_with_limits(&lim, ptr::null());
            assert!(!Lf.is_null());
            let _gf = StateGuard(Lf);
            luaL_openlibs(Lf);

            unsafe extern "C-unwind" fn burn_fuel_in_c(L: *mut lua_State) -> c_int {
                unsafe {
                    luaL_loadstring(
                        L,
                        c"local x = 0; for i = 1, 100000 do x = x + i end".as_ptr(),
                    );
                    let st = lua_pcall(L, 0, 0, 0);
                    assert_eq!(st, LUA_ERRRUN);
                    let inner_msg = cstr(lua_tolstring(L, -1, ptr::null_mut()));
                    assert!(
                        inner_msg.contains("fuel"),
                        "inner pcall on 0 fuel must report fuel limit, got: {inner_msg:?}"
                    );
                    assert_ne!(inner_msg, "not enough memory");
                    lua_pushinteger(L, st as lua_Integer);
                    2
                }
            }
            lua_pushcclosure(Lf, Some(burn_fuel_in_c), 0);
            lua_setfield(Lf, LUA_GLOBALSINDEX, c"burn_fuel_in_c".as_ptr());

            // Calling `burn_fuel_in_c` via `lua_pcall`: inner `lua_pcall` hits `Limit::FuelPerCall`,
            // pushes the pre-interned fuel diagnostic string (NOT `"not enough memory"`!), and returns it.
            lua_getfield(Lf, LUA_GLOBALSINDEX, c"burn_fuel_in_c".as_ptr());
            let outer_st = lua_pcall(Lf, 0, 2, 0);
            assert!(
                outer_st == LUA_OK || outer_st == LUA_ERRRUN,
                "unexpected status {outer_st}"
            );
            let msg = if outer_st == LUA_OK {
                cstr(lua_tolstring(Lf, -2, ptr::null_mut()))
            } else {
                cstr(lua_tolstring(Lf, -1, ptr::null_mut()))
            };
            assert!(
                msg.contains("fuel"),
                "expected fuel limit message, got: {msg:?}"
            );
            assert_ne!(msg, "not enough memory");

            // Also verify tiny `string_length = 16` still creates states cleanly using short fallbacks.
            let mut lim_tiny: luagee_Limits = core::mem::zeroed();
            luagee_default_limits(&mut lim_tiny);
            lim_tiny.string_length = 16;
            let Lt = luagee_newstate_with_limits(&lim_tiny, ptr::null());
            assert!(!Lt.is_null());
            let _gt = StateGuard(Lt);
        }
    }
}

#[test]
fn p2_pushcclosure_null_topointer_and_limits_struct_size_abi() {
    unsafe {
        let L = luaL_newstate();
        assert!(!L.is_null());
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        // 1. `lua_pushcclosure(L, NULL, n)` pops the `n` upvalues cleanly and pushes `nil`.
        lua_pushinteger(L, 11);
        lua_pushinteger(L, 22);
        lua_pushcclosure(L, None, 2);
        assert_eq!(lua_gettop(L), 1);
        assert_eq!(lua_type(L, -1), LUA_TNIL);
        lua_settop(L, 0);

        // 2. `lua_topointer` on `_G`, fresh table, and C function are non-NULL and pairwise distinct.
        lua_pushvalue(L, LUA_GLOBALSINDEX);
        let p_g = lua_topointer(L, -1);
        lua_createtable(L, 0, 0);
        let p_t = lua_topointer(L, -1);
        unsafe extern "C-unwind" fn id_fn(_L: *mut lua_State) -> c_int {
            0
        }
        lua_pushcclosure(L, Some(id_fn), 0);
        let p_f = lua_topointer(L, -1);
        assert!(!p_g.is_null());
        assert!(!p_t.is_null());
        assert!(!p_f.is_null());
        assert_ne!(p_g, p_t);
        assert_ne!(p_g, p_f);
        assert_ne!(p_t, p_f);
        lua_settop(L, 0);

        // 3. `luagee_Limits.struct_size` ABI validation on default, newstate, set_limits, and get_limits.
        let expected_size = core::mem::size_of::<luagee_Limits>() as u32;
        let mut lim: luagee_Limits = core::mem::zeroed();
        assert_ne!(luagee_get_limits(L, &mut lim), 0);
        assert_ne!(luagee_set_limits(L, &lim), 0);
        assert!(luagee_newstate_with_limits(&lim, ptr::null()).is_null());

        luagee_default_limits(&mut lim);
        assert_eq!(lim.struct_size, expected_size);
        assert_eq!(luagee_get_limits(L, &mut lim), 0);
        assert_eq!(luagee_set_limits(L, &lim), 0);

        // Truncated or oversized `struct_size` must be rejected by all three entry points.
        for bad_sz in [0u32, expected_size - 4, expected_size + 8] {
            let mut bad = lim;
            bad.struct_size = bad_sz;
            assert_ne!(luagee_get_limits(L, &mut bad), 0);
            assert_ne!(luagee_set_limits(L, &bad), 0);
            assert!(luagee_newstate_with_limits(&bad, ptr::null()).is_null());
        }
    }
}

#[test]
fn numeric_upvalue_is_converted_to_a_lua_string() {
    unsafe extern "C-unwind" fn convert(L: *mut lua_State) -> c_int {
        unsafe {
            let idx = LUA_GLOBALSINDEX - 1;
            assert_eq!(cstr(lua_tolstring(L, idx, ptr::null_mut())), "42");
            lua_pushvalue(L, idx);
            let idx2 = LUA_GLOBALSINDEX - 2;
            assert_eq!(lua_objlen(L, idx2), 3);
            lua_pushvalue(L, idx2);
            2
        }
    }

    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        lua_pushinteger(L, 42);
        lua_pushinteger(L, 123);
        lua_pushcclosure(L, Some(convert), 2);
        assert_eq!(lua_pcall(L, 0, 2, 0), LUA_OK);
        assert_eq!(lua_type(L, -2), LUA_TSTRING);
        assert_eq!(cstr(lua_tolstring(L, -2, ptr::null_mut())), "42");
        assert_eq!(lua_type(L, -1), LUA_TSTRING);
        assert_eq!(cstr(lua_tolstring(L, -1, ptr::null_mut())), "123");
    }
}

#[test]
fn hostile_nan_payloads_stay_numbers_across_capi_boundary() {
    const HOSTILE_NAN_BITS: &[u64] = &[
        0x7ff0_0000_0000_0001,
        0x7ff7_ffff_ffff_ffff,
        0x7ff8_0000_0000_0000,
        0x7fff_ffff_ffff_ffff,
        0xfff0_0000_0000_0001,
        0xfff8_0000_0000_0000,
        0xfff8_1234_5678_9abc,
        0xfff9_0000_0000_0000,
        0xfff9_0000_0000_0001,
        0xfff9_0000_0000_0002,
        0xfffa_0001_0000_0000,
        0xfffb_0001_0000_0000,
        0xfffc_0001_0000_0000,
        0xfffd_0001_0000_0000,
        0xfffe_0001_0000_0000,
        0xffff_0001_0000_0000,
        0xffff_ffff_ffff_fffd,
        0xffff_ffff_ffff_fffe,
        0xffff_ffff_ffff_ffff,
    ];

    unsafe {
        let L = luaL_newstate();
        assert!(!L.is_null());
        let _guard = StateGuard(L);
        luaL_openlibs(L);

        let checker = c"local x = ...\n\
            assert(type(x) == 'number', 'got ' .. type(x))\n\
            assert(x ~= x, 'must be NaN')\n\
            assert(tostring(x) == 'nan', 'got ' .. tostring(x))\n\
            collectgarbage('collect')\n\
            return x";

        for &bits in HOSTILE_NAN_BITS {
            lua_pushnumber(L, f64::from_bits(bits));
            assert_eq!(lua_type(L, -1), LUA_TNUMBER, "bits={bits:#018x}");
            assert!(lua_tonumber(L, -1).is_nan(), "bits={bits:#018x}");

            assert_eq!(luaL_loadstring(L, checker.as_ptr()), LUA_OK);
            lua_insert(L, -2);
            assert_eq!(lua_pcall(L, 1, 1, 0), LUA_OK, "bits={bits:#018x}");
            assert_eq!(lua_type(L, -1), LUA_TNUMBER, "bits={bits:#018x}");
            assert!(lua_tonumber(L, -1).is_nan(), "bits={bits:#018x}");
            lua_settop(L, -2);
            lua_gc(L, LUA_GCCOLLECT, 0);
        }
    }
}

/// A state with all libraries, and with `memory` bytes for everything.
unsafe fn state_with_memory(memory: usize) -> *mut lua_State {
    unsafe {
        let mut limits: luagee_Limits = core::mem::zeroed();
        luagee_default_limits(&mut limits);
        limits.memory = memory;
        let L = luagee_newstate_with_limits(&limits, ptr::null());
        assert!(!L.is_null());
        luaL_openlibs(L);
        L
    }
}

unsafe extern "C-unwind" fn do_nothing(_L: *mut lua_State) -> c_int {
    0
}

unsafe fn set_global_function(L: *mut lua_State, name: &CStr, function: lua_CFunction) {
    unsafe {
        lua_pushcclosure(L, Some(function), 0);
        lua_setfield(L, LUA_GLOBALSINDEX, name.as_ptr());
    }
}

/// Runs `code` with a whole tick's fuel; on failure gives the status and the message.
unsafe fn run(L: *mut lua_State, code: &CStr) -> Result<(), (c_int, String)> {
    unsafe {
        luagee_reset_tick_fuel(L);
        match dostring(L, code) {
            LUA_OK => Ok(()),
            status => Err((status, cstr(lua_tolstring(L, -1, ptr::null_mut())))),
        }
    }
}

#[test]
fn coroutines_that_called_a_c_function_leave_no_host_memory_behind() {
    const MEMORY: usize = 1024 * 1024;
    unsafe {
        let L = state_with_memory(MEMORY);
        let _guard = StateGuard(L);
        set_global_function(L, c"do_nothing", do_nothing);
        let ten_thousand = c"for _ = 1, 10000 do coroutine.wrap(function() do_nothing() end)() end";

        assert_eq!(run(L, ten_thousand), Ok(()));
        let held = HELD.get();
        for _ in 0..20 {
            assert_eq!(run(L, ten_thousand), Ok(()));
        }
        let left = HELD.get() - held;
        assert!(
            left < MEMORY as isize,
            "200,000 coroutines left {left} bytes"
        );
    }
}

#[test]
fn finished_coroutines_that_are_kept_hold_nothing_of_their_calls_arguments() {
    const MEMORY: usize = 4 * 1024 * 1024;
    unsafe {
        let L = state_with_memory(MEMORY);
        let _guard = StateGuard(L);
        set_global_function(L, c"do_nothing", do_nothing);
        assert_eq!(
            run(
                L,
                c"kept, arguments = {}, {}
                for i = 1, 1000 do arguments[i] = i end"
            ),
            Ok(())
        );
        let held = HELD.get();
        for _ in 0..100 {
            assert_eq!(
                run(
                    L,
                    c"for _ = 1, 10 do
                        local thread = coroutine.create(function() do_nothing(unpack(arguments)) end)
                        assert(coroutine.resume(thread))
                        kept[#kept + 1] = thread
                    end"
                ),
                Ok(())
            );
        }
        let grown = HELD.get() - held;
        assert!(
            grown < MEMORY as isize,
            "1,000 finished coroutines hold {grown} bytes"
        );
    }
}

#[test]
fn suspended_coroutines_hold_nothing_of_what_they_yielded_once_it_is_popped() {
    const MEMORY: usize = 4 * 1024 * 1024;
    unsafe {
        let L = state_with_memory(MEMORY);
        let _guard = StateGuard(L);
        assert_eq!(
            run(
                L,
                c"values = {}
                for i = 1, 1000 do values[i] = i end
                function yield_all() coroutine.yield(unpack(values)) end"
            ),
            Ok(())
        );
        // What the interpreter itself keeps of a suspended coroutine, it counts.
        let uncounted = || HELD.get() - luagee_memory_used(L) as isize;
        let before = uncounted();
        for _ in 0..500 {
            luagee_reset_tick_fuel(L);
            let co = lua_newthread(L);
            lua_getfield(co, LUA_GLOBALSINDEX, c"yield_all".as_ptr());
            assert_eq!(lua_resume(co, 0), LUA_YIELD);
            assert_eq!(lua_gettop(co), 1000);
            lua_settop(co, 0);
        }
        let grown = uncounted() - before;
        assert!(
            grown < 1024 * 1024,
            "500 suspended coroutines hold {grown} bytes beside the interpreter's"
        );
    }
}

#[test]
fn suspended_coroutines_hold_nothing_of_what_was_taken_off_one_by_one() {
    unsafe fn store(co: *mut lua_State) {
        unsafe {
            lua_createtable(co, 1000, 0);
            lua_insert(co, 1);
            for index in (1..=1000).rev() {
                lua_rawseti(co, 1, index);
            }
        }
    }
    unsafe fn remove(co: *mut lua_State) {
        unsafe {
            while lua_gettop(co) > 1 {
                lua_remove(co, -1);
            }
        }
    }
    unsafe fn replace(co: *mut lua_State) {
        unsafe {
            while lua_gettop(co) > 1 {
                lua_replace(co, 1);
            }
        }
    }

    let grown = [store as unsafe fn(*mut lua_State), remove, replace].map(|take_off| unsafe {
        let L = state_with_memory(16 * 1024 * 1024);
        let _guard = StateGuard(L);
        assert_eq!(
            run(
                L,
                c"values = {}
                for i = 1, 1000 do values[i] = i end
                function yield_all() coroutine.yield(unpack(values)) end"
            ),
            Ok(())
        );
        let uncounted = || HELD.get() - luagee_memory_used(L) as isize;
        let before = uncounted();
        for _ in 0..300 {
            luagee_reset_tick_fuel(L);
            let co = lua_newthread(L);
            lua_getfield(co, LUA_GLOBALSINDEX, c"yield_all".as_ptr());
            assert_eq!(lua_resume(co, 0), LUA_YIELD);
            assert_eq!(lua_gettop(co), 1000);
            take_off(co);
            assert_eq!(lua_gettop(co), 1);
        }
        uncounted() - before
    });
    assert!(
        grown.iter().all(|&bytes| bytes < 1024 * 1024),
        "300 suspended coroutines hold {grown:?} bytes beside the interpreter's"
    );
}

#[test]
fn a_call_from_lua_collects_garbage_for_its_arguments_and_keeps_them() {
    unsafe extern "C-unwind" fn give_back(L: *mut lua_State) -> c_int {
        unsafe { lua_gettop(L) }
    }
    unsafe {
        let L = state_with_memory(512 * 1024);
        let _guard = StateGuard(L);
        set_global_function(L, c"give_back", give_back);
        assert_eq!(run(L, c"garbage = string.rep('x', 65536)"), Ok(()));
        let code = c"garbage = nil
            local list, text = give_back({ 'a' .. 1 }, 'b' .. 2)
            assert(list[1] == 'a1' and text == 'b2')";
        assert_eq!(luaL_loadstring(L, code.as_ptr()), LUA_OK);

        // The stack takes all that is left of the memory, but for the function to call.
        lua_settop(L, LUAI_MAXSTACK as c_int);
        assert!(lua_gettop(L) < LUAI_MAXSTACK as c_int);
        lua_settop(L, -2);
        lua_pushvalue(L, 1);
        assert_eq!(lua_checkstack(L, 1), 0);

        let status = lua_pcall(L, 0, 0, 0);
        let message = lua_tolstring(L, -1, ptr::null_mut());
        assert_eq!(status, LUA_OK, "{:?}", message.as_ref().map(|m| cstr(m)));
    }
}

#[test]
fn states_of_kept_coroutines_count_against_the_memory_limit() {
    const MEMORY: usize = 1024 * 1024;
    unsafe {
        let L = state_with_memory(MEMORY);
        let _guard = StateGuard(L);
        set_global_function(L, c"do_nothing", do_nothing);
        let held = HELD.get();
        let (status, message) = run(
            L,
            c"kept = {}
            while true do
                local thread = coroutine.create(do_nothing)
                coroutine.resume(thread)
                kept[#kept + 1] = thread
            end",
        )
        .unwrap_err();
        assert_eq!(
            (status, message.as_str()),
            (LUA_ERRMEM, "not enough memory")
        );
        let grown = HELD.get() - held;
        assert!(
            grown < 2 * MEMORY as isize,
            "{grown} bytes are held where the limit is {MEMORY}"
        );
    }
}

#[test]
fn states_of_collected_coroutines_make_room_for_what_is_needed() {
    const MEMORY: usize = 1024 * 1024;
    unsafe {
        let L = state_with_memory(MEMORY);
        let _guard = StateGuard(L);
        set_global_function(L, c"do_nothing", do_nothing);
        assert_eq!(
            run(
                L,
                c"kept = {}
                for i = 1, 500 do
                    kept[i] = coroutine.create(do_nothing)
                    assert(coroutine.resume(kept[i]))
                end
                kept = nil"
            ),
            Ok(())
        );
        lua_gc(L, LUA_GCCOLLECT, 0);

        // Slots for most of what the limit leaves, which only fit where the coroutines' states were.
        let slots = (MEMORY * 9 / 10 / 32) as c_int;
        assert_eq!(lua_checkstack(L, slots), 1);
        lua_settop(L, slots);
        assert_eq!(lua_gettop(L), slots);
    }
}

/// Leaves the states of `count` collected coroutines for the next function that needs their room.
unsafe fn leave_dead_states(L: *mut lua_State, count: usize) {
    unsafe {
        set_global_function(L, c"do_nothing", do_nothing);
        let code = format!(
            "local kept = {{}}
            for i = 1, {count} do
                kept[i] = coroutine.create(do_nothing)
                coroutine.resume(kept[i])
            end\0"
        );
        assert_eq!(
            run(L, CStr::from_bytes_with_nul(code.as_bytes()).unwrap()),
            Ok(())
        );
        lua_gc(L, LUA_GCCOLLECT, 0);
    }
}

#[test]
fn a_formatted_message_has_the_room_that_dead_coroutines_left() {
    unsafe extern "C-unwind" fn version(L: *mut lua_State) -> c_int {
        unsafe {
            lua_pushfstring(L, c"version %d.%d".as_ptr(), 5 as c_int, 1 as c_int);
            1
        }
    }
    unsafe {
        let L = state_with_memory(1024 * 1024);
        let _guard = StateGuard(L);
        set_global_function(L, c"do_nothing", do_nothing);
        set_global_function(L, c"version", version);
        assert_eq!(
            run(
                L,
                c"local kept = {}
                for i = 1, 750 do
                    kept[i] = coroutine.create(do_nothing)
                    coroutine.resume(kept[i])
                end
                kept = nil
                data = string.rep('d', 600 * 1024)
                local ok, text = pcall(version)
                assert(ok and text == 'version 5.1', text)"
            ),
            Ok(())
        );
    }
}

#[test]
fn a_long_formatted_string_has_the_room_that_dead_coroutines_left() {
    unsafe extern "C-unwind" fn copy(L: *mut lua_State) -> c_int {
        unsafe {
            lua_pushfstring(L, c"%s".as_ptr(), lua_tolstring(L, 1, ptr::null_mut()));
            1
        }
    }
    unsafe {
        let L = state_with_memory(1024 * 1024);
        let _guard = StateGuard(L);
        set_global_function(L, c"copy", copy);
        leave_dead_states(L, 900);
        assert_eq!(
            run(
                L,
                c"local text = string.rep('x', 128 * 1024) assert(copy(text) == text)"
            ),
            Ok(())
        );
    }
}

#[test]
fn each_piece_of_a_formatted_string_may_need_a_collection() {
    unsafe extern "C-unwind" fn twice(L: *mut lua_State) -> c_int {
        unsafe {
            // Not a string of the interpreter: only what is formatted takes room there.
            let piece = [[b'p'; 200 * 1024].as_slice(), b"\0"].concat();
            let piece = piece.as_ptr().cast::<c_char>();
            lua_pushfstring(L, c"%s%s".as_ptr(), piece, piece);
            1
        }
    }
    unsafe {
        let L = state_with_memory(1024 * 1024);
        let _guard = StateGuard(L);
        set_global_function(L, c"twice", twice);
        leave_dead_states(L, 500);
        // The first piece fits where the states were, and the second only where the garbage is.
        assert_eq!(
            run(
                L,
                c"local garbage = string.rep('g', 500 * 1024)
                garbage = nil
                assert(#twice() == 400 * 1024)"
            ),
            Ok(())
        );
    }
}

#[test]
fn a_collection_that_frees_much_costs_no_fuel() {
    let [short_of_room, roomy] = [LUAI_MAXSTACK as c_int, 2].map(|slots| unsafe {
        let L = state_with_memory(512 * 1024);
        let _guard = StateGuard(L);
        set_global_function(L, c"do_nothing", do_nothing);
        assert_eq!(run(L, c"garbage = string.rep('x', 65536)"), Ok(()));
        let code = c"garbage = nil
            local seen = setmetatable({ {} }, { __mode = 'v' })
            do_nothing('argument')
            collected = seen[1] == nil";
        assert_eq!(luaL_loadstring(L, code.as_ptr()), LUA_OK);
        lua_settop(L, slots);
        lua_settop(L, -2);
        lua_pushvalue(L, 1);

        luagee_reset_tick_fuel(L);
        assert_eq!(lua_pcall(L, 0, 0, 0), LUA_OK);
        let fuel = luagee_fuel_used(L);
        lua_settop(L, 0);
        lua_getfield(L, LUA_GLOBALSINDEX, c"collected".as_ptr());
        (lua_toboolean(L, -1), fuel)
    });
    assert_eq!((short_of_room.0, roomy.0), (1, 0));
    assert_eq!(short_of_room.1, roomy.1);
}

#[test]
fn collections_near_the_limit_are_paid_for_in_fuel() {
    const MEMORY: usize = 4 * 1024 * 1024;
    const FUEL: u64 = 200_000;
    unsafe extern "C-unwind" fn one(L: *mut lua_State) -> c_int {
        unsafe {
            lua_pushnumber(L, 1.0);
            1
        }
    }
    unsafe {
        let L = state_with_memory(MEMORY);
        let _guard = StateGuard(L);
        set_global_function(L, c"do_nothing", do_nothing);
        set_global_function(L, c"one", one);
        // Live objects, and live coroutines until the C API has no room for another.
        assert_eq!(run(L, c"objects, threads = {}, {}"), Ok(()));
        for _ in 0..3 {
            let code = c"for _ = 1, 10000 do objects[#objects + 1] = {} end";
            assert_eq!(run(L, code), Ok(()));
        }
        let fill = c"while true do
            local thread = coroutine.create(do_nothing)
            coroutine.resume(thread)
            threads[#threads + 1] = thread
        end";
        assert_eq!(run(L, fill).unwrap_err().0, LUA_ERRMEM);
        lua_settop(L, 0);
        // Room for little more than what one of the calls below leaves behind.
        assert_eq!(
            run(L, c"for _ = 1, 4 do threads[#threads] = nil end"),
            Ok(())
        );
        lua_gc(L, LUA_GCCOLLECT, 0);

        let mut limits: luagee_Limits = core::mem::zeroed();
        luagee_default_limits(&mut limits);
        assert_eq!(luagee_get_limits(L, &mut limits), 0);
        limits.fuel_per_call = FUEL;
        limits.fuel_per_tick = FUEL;
        assert_eq!(luagee_set_limits(L, &limits), 0);

        // An entry of a weak table says whether there was a collection since.
        let calls = c"calls, collections, wrong = 0, 0, 0
            local seen = setmetatable({}, { __mode = 'k' })
            for i = 1, 500 do
                seen[{}] = true
                local garbage = string.rep('g', 3000) .. i
                if one(garbage) ~= 1 then wrong = wrong + 1 end
                calls = calls + 1
                if next(seen) == nil then collections = collections + 1 end
            end";
        let result = run(L, calls);
        lua_settop(L, 0);
        let [calls, collections, wrong] = [c"calls", c"collections", c"wrong"].map(|name| {
            lua_getfield(L, LUA_GLOBALSINDEX, name.as_ptr());
            lua_tointeger(L, -1)
        });
        println!("{result:?}: {calls} calls, {collections} collections, {wrong} wrong");
        assert_eq!(wrong, 0, "values were lost");
        assert!(collections > 0, "the limit was not reached");
        assert!(
            collections < 20,
            "{collections} collections in {calls} calls for {FUEL} fuel"
        );
    }
}

thread_local! {
    /// Whether the watched state was gone while a function was still at work on it.
    static GONE_IN_USE: Cell<bool> = const { Cell::new(false) };
}

/// Makes a coroutine that only the global `co` refers to, and watches its state.
unsafe fn watched_coroutine(L: *mut lua_State) -> *mut lua_State {
    unsafe {
        let co = lua_newthread(L);
        lua_setfield(L, LUA_GLOBALSINDEX, c"co".as_ptr());
        WATCHED.set(co.cast());
        GONE_IN_USE.set(false);
        co
    }
}

/// Drops the last reference to the watched coroutine, collects it, and makes enough others for its state to go.
unsafe fn drop_watched_coroutine(L: *mut lua_State) {
    unsafe {
        lua_pushnil(L);
        lua_setfield(L, LUA_GLOBALSINDEX, c"co".as_ptr());
        lua_gc(L, LUA_GCCOLLECT, 0);
        for _ in 0..200 {
            lua_newthread(L);
            lua_settop(L, -2);
        }
    }
}

/// Drops the coroutine that called it, then raises an error through that.
unsafe extern "C-unwind" fn drop_caller_and_raise(L: *mut lua_State) -> c_int {
    unsafe {
        drop_watched_coroutine(L);
        if WATCHED.get().is_null() {
            // To raise it would read the state that is gone.
            GONE_IN_USE.set(true);
            return 0;
        }
        lua_pushstring(L, c"boom".as_ptr());
        lua_error(L)
    }
}

#[test]
fn a_reader_may_drop_the_last_reference_to_its_coroutine() {
    struct Source {
        main: *mut lua_State,
        reads: usize,
    }
    unsafe extern "C-unwind" fn dropping_reader(
        co: *mut lua_State,
        source: *mut c_void,
        size: *mut usize,
    ) -> *const c_char {
        unsafe {
            let source = &mut *source.cast::<Source>();
            source.reads += 1;
            if source.reads == 1 {
                drop_watched_coroutine(source.main);
                *size = 8;
                return c"return 1".as_ptr();
            }
            GONE_IN_USE.set(WATCHED.get().is_null());
            if !GONE_IN_USE.get() {
                assert_eq!(lua_gettop(co), 0);
            }
            *size = 0;
            ptr::null()
        }
    }

    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        let co = watched_coroutine(L);
        let mut source = Source { main: L, reads: 0 };
        let status = lua_load(
            co,
            Some(dropping_reader),
            ptr::addr_of_mut!(source).cast(),
            c"=dropping".as_ptr(),
        );
        assert!(!GONE_IN_USE.get(), "the reader's own state was freed");
        assert_eq!((status, source.reads), (LUA_OK, 2));

        drop_watched_coroutine(L);
        assert!(WATCHED.get().is_null(), "the state outlived its use");
    }
}

#[test]
fn a_callee_may_drop_the_last_reference_to_the_coroutine_that_called_it() {
    unsafe extern "C-unwind" fn call(L: *mut lua_State) -> c_int {
        unsafe {
            let co = lua_touserdata(L, 1).cast::<lua_State>();
            lua_pushcclosure(co, Some(drop_caller_and_raise), 0);
            lua_call(co, 0, 0);
            0
        }
    }
    unsafe extern "C-unwind" fn index(L: *mut lua_State) -> c_int {
        unsafe {
            let co = lua_touserdata(L, 1).cast::<lua_State>();
            lua_createtable(co, 0, 0);
            lua_createtable(co, 0, 1);
            lua_pushcclosure(co, Some(drop_caller_and_raise), 0);
            lua_setfield(co, -2, c"__index".as_ptr());
            lua_setmetatable(co, -2);
            lua_getfield(co, -1, c"field".as_ptr());
            0
        }
    }
    unsafe extern "C-unwind" fn collect(L: *mut lua_State) -> c_int {
        unsafe {
            let co = lua_touserdata(L, 1).cast::<lua_State>();
            lua_newuserdata(co, 1);
            lua_createtable(co, 0, 1);
            lua_pushcclosure(co, Some(drop_caller_and_raise), 0);
            lua_setfield(co, -2, c"__gc".as_ptr());
            lua_setmetatable(co, -2);
            lua_settop(co, 0);
            lua_gc(co, LUA_GCCOLLECT, 0)
        }
    }

    unsafe extern "C-unwind" fn drop_from_main_and_raise(co: *mut lua_State) -> c_int {
        unsafe {
            drop_watched_coroutine(lua_touserdata(co, 1).cast());
            if WATCHED.get().is_null() {
                GONE_IN_USE.set(true);
                return 0;
            }
            lua_error(co)
        }
    }
    unsafe extern "C-unwind" fn call_protected(L: *mut lua_State) -> c_int {
        unsafe {
            let co = lua_touserdata(L, 1).cast::<lua_State>();
            let status = lua_cpcall(co, Some(drop_from_main_and_raise), L.cast());
            if status != LUA_ERRRUN {
                return 0;
            }
            lua_pushstring(L, c"boom".as_ptr());
            lua_error(L)
        }
    }

    for uses_coroutine in [call as lua_CFunction, index, collect, call_protected] {
        unsafe {
            let L = luaL_newstate();
            let _guard = StateGuard(L);
            let co = watched_coroutine(L);
            let status = lua_cpcall(L, Some(uses_coroutine), co.cast());
            assert!(!GONE_IN_USE.get(), "the caller's own state was freed");
            assert_eq!(status, LUA_ERRRUN);
            assert!(cstr(lua_tolstring(L, -1, ptr::null_mut())).ends_with("boom"));

            drop_watched_coroutine(L);
            assert!(WATCHED.get().is_null(), "the state outlived its use");
        }
    }
}

#[test]
fn a_reader_cannot_yield_but_the_function_that_loads_still_can() {
    unsafe extern "C-unwind" fn yielding_reader(
        L: *mut lua_State,
        _data: *mut c_void,
        size: *mut usize,
    ) -> *const c_char {
        unsafe {
            lua_yield(L, 0);
            *size = 0;
            ptr::null()
        }
    }
    unsafe extern "C-unwind" fn load_then_yield(L: *mut lua_State) -> c_int {
        unsafe {
            let status = lua_load(L, Some(yielding_reader), ptr::null_mut(), c"=r".as_ptr());
            lua_pushinteger(L, status as lua_Integer);
            lua_yield(L, 2)
        }
    }
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        let co = lua_newthread(L);
        lua_pushcclosure(co, Some(load_then_yield), 0);
        assert_eq!(lua_resume(co, 0), LUA_YIELD);
        assert_eq!(lua_tointeger(co, -1), LUA_ERRRUN as lua_Integer);
        assert_eq!(
            cstr(lua_tolstring(co, -2, ptr::null_mut())),
            "attempt to yield across metamethod/C-call boundary"
        );
    }
}

/// Gives the main thread a global `x = 1`, and a new coroutine globals of its own where `x = 99`.
unsafe fn coroutine_with_own_globals(L: *mut lua_State) -> *mut lua_State {
    unsafe {
        lua_pushinteger(L, 1);
        lua_setfield(L, LUA_GLOBALSINDEX, c"x".as_ptr());
        let co = lua_newthread(L);
        lua_createtable(co, 0, 1);
        lua_pushinteger(co, 99);
        lua_setfield(co, -2, c"x".as_ptr());
        lua_replace(co, LUA_GLOBALSINDEX);
        co
    }
}

/// Pops what `index` has under `x`.
unsafe fn x_of(L: *mut lua_State, index: c_int) -> lua_Integer {
    unsafe {
        lua_getfield(L, index, c"x".as_ptr());
        let x = lua_tointeger(L, -1);
        lua_settop(L, -2);
        x
    }
}

#[test]
fn a_coroutines_own_globals_are_not_the_main_threads() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        let co = coroutine_with_own_globals(L);
        assert_eq!(x_of(L, LUA_GLOBALSINDEX), 1);
        assert_eq!(x_of(co, LUA_GLOBALSINDEX), 99);
        assert_eq!(x_of(co, LUA_ENVIRONINDEX), 99);
        let child = lua_newthread(co);
        assert_eq!(x_of(child, LUA_GLOBALSINDEX), 99);
    }
}

#[test]
fn a_chunk_has_the_globals_of_the_coroutine_that_loads_it() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        let co = coroutine_with_own_globals(L);
        for (loader, x) in [(co, 99), (L, 1)] {
            assert_eq!(luaL_loadstring(loader, c"return x".as_ptr()), LUA_OK);
            lua_call(loader, 0, 1);
            assert_eq!(lua_tointeger(loader, -1), x);
        }
    }
}

#[test]
fn a_c_function_has_the_globals_of_the_coroutine_that_makes_it() {
    unsafe extern "C-unwind" fn environment_and_globals(L: *mut lua_State) -> c_int {
        unsafe {
            lua_getfield(L, LUA_ENVIRONINDEX, c"x".as_ptr());
            lua_getfield(L, LUA_GLOBALSINDEX, c"x".as_ptr());
            2
        }
    }
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        let co = coroutine_with_own_globals(L);

        lua_pushcclosure(L, Some(environment_and_globals), 0);
        lua_call(L, 0, 2);
        assert_eq!((lua_tointeger(L, -2), lua_tointeger(L, -1)), (1, 1));

        lua_pushcclosure(co, Some(environment_and_globals), 0);
        assert_eq!(lua_resume(co, 0), LUA_OK);
        assert_eq!((lua_tointeger(co, -2), lua_tointeger(co, -1)), (99, 99));
    }
}

#[test]
fn a_panic_handler_that_unwinds_sees_the_next_unprotected_error_too() {
    unsafe extern "C-unwind" fn unwind_with_message(L: *mut lua_State) -> c_int {
        let message = unsafe { cstr(lua_tolstring(L, -1, ptr::null_mut())) };
        std::panic::resume_unwind(Box::new(message))
    }
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        lua_atpanic(L, Some(unwind_with_message));
        for error in [c"first", c"second"] {
            lua_pushstring(L, error.as_ptr());
            let payload = std::panic::catch_unwind(AssertUnwindSafe(|| lua_error(L))).unwrap_err();
            assert_eq!(
                payload.downcast_ref::<String>().map(String::as_str),
                error.to_str().ok()
            );
        }
    }
}

#[test]
fn gsub_builds_no_result_that_is_over_the_memory_limit() {
    const MEMORY: usize = 256 * 1024;
    unsafe extern "C-unwind" fn thousandfold(L: *mut lua_State) -> c_int {
        unsafe {
            let text = [[b'a'; 4000].as_slice(), b"\0"].concat();
            let replacement = [[b'b'; 1000].as_slice(), b"\0"].concat();
            luaL_gsub(
                L,
                text.as_ptr().cast(),
                c"a".as_ptr(),
                replacement.as_ptr().cast(),
            );
            1
        }
    }
    unsafe {
        let L = state_with_memory(MEMORY);
        let _guard = StateGuard(L);
        let held = HELD.get();
        MOST_HELD.set(held);
        assert_eq!(
            lua_cpcall(L, Some(thousandfold), ptr::null_mut()),
            LUA_ERRMEM
        );
        assert_eq!(
            cstr(lua_tolstring(L, -1, ptr::null_mut())),
            "not enough memory"
        );
        let most = MOST_HELD.get() - held;
        assert!(
            most < MEMORY as isize,
            "{most} bytes were held for a result of 4,000,000"
        );
    }
}

#[test]
fn gsub_replaces_from_left_to_right_without_overlaps() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        for (text, pattern, replacement, result) in [
            (c"aaaaa", c"aa", c"b", "bba"),
            (c"a.b.c", c".", c"::", "a::b::c"),
            (c"--x--", c"--", c"", "x"),
            (c"none", c"absent", c"!", "none"),
            (c"short", c"longer than that", c"!", "short"),
            (c"kept", c"", c"!", "kept"),
            (c"", c"a", c"b", ""),
        ] {
            let replaced = luaL_gsub(L, text.as_ptr(), pattern.as_ptr(), replacement.as_ptr());
            assert_eq!(cstr(replaced), result);
            assert_eq!(cstr(lua_tolstring(L, -1, ptr::null_mut())), result);
        }
    }
}

#[test]
fn an_error_on_a_full_stack_has_its_own_message() {
    unsafe extern "C-unwind" fn yield_outside(L: *mut lua_State) -> c_int {
        unsafe { lua_yield(L, 0) }
    }
    unsafe extern "C-unwind" fn next_of_number(L: *mut lua_State) -> c_int {
        unsafe {
            assert_eq!(lua_type(L, lua_upvalueindex(1)), LUA_TNUMBER);
            lua_next(L, lua_upvalueindex(1))
        }
    }
    unsafe extern "C-unwind" fn call_nothing(L: *mut lua_State) -> c_int {
        unsafe {
            assert_eq!(lua_pcall(L, 0, 0, 0), LUA_ERRRUN);
            lua_error(L)
        }
    }
    unsafe extern "C-unwind" fn load_nonsense(L: *mut lua_State) -> c_int {
        unsafe {
            assert_eq!(luaL_loadstring(L, c"nonsense".as_ptr()), LUA_ERRSYNTAX);
            lua_error(L)
        }
    }
    unsafe extern "C-unwind" fn load_no_file(L: *mut lua_State) -> c_int {
        unsafe {
            assert_eq!(luaL_loadfile(L, ptr::null()), LUA_ERRFILE);
            lua_error(L)
        }
    }

    let messages = [
        yield_outside as lua_CFunction,
        next_of_number,
        call_nothing,
        load_nonsense,
        load_no_file,
    ]
    .map(|raises| unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        // The function takes the last slot, and is called without arguments: its own frame has no room at all.
        lua_settop(L, LUAI_MAXSTACK as c_int - 1);
        lua_pushnumber(L, 5.0);
        assert_eq!(lua_gettop(L), LUAI_MAXSTACK as c_int);
        lua_pushcclosure(L, Some(raises), 1);
        assert_eq!(lua_pcall(L, 0, 0, 0), LUA_ERRRUN);
        match lua_type(L, -1) {
            LUA_TSTRING => cstr(lua_tolstring(L, -1, ptr::null_mut())),
            other => cstr(lua_typename(L, other)),
        }
    });
    assert_eq!(
        messages,
        [
            "attempt to yield from outside a coroutine",
            "table expected to 'lua_next'",
            "attempt to call a nil value",
            "[string \"nonsense\"]:1: '=' expected near '<eof>'",
            "cannot open <null>: invalid filename",
        ]
    );
}

#[test]
fn addvalue_pops_what_is_neither_a_string_nor_a_number() {
    unsafe {
        let L = luaL_newstate();
        let _guard = StateGuard(L);
        let mut buffer: luaL_Buffer = core::mem::zeroed();
        luaL_buffinit(L, &mut buffer);
        luaL_addstring(&mut buffer, c"kept".as_ptr());
        lua_pushinteger(L, 7);
        lua_createtable(L, 0, 0);
        luaL_addvalue(&mut buffer);
        assert_eq!(lua_gettop(L), 1);
        luaL_addvalue(&mut buffer);
        assert_eq!(lua_gettop(L), 0);
        luaL_pushresult(&mut buffer);
        assert_eq!(cstr(lua_tolstring(L, -1, ptr::null_mut())), "kept7");
    }
}
