//! Lua 5.1 C-API ABI types and constants matching `include/{luaconf.h,lua.h,lauxlib.h,lualib.h,luagee_capi.h}`.

use core::ffi::{c_char, c_double, c_int, c_void};

use crate::state::lua_State;

pub type lua_Number = c_double;
pub type lua_Integer = isize;

/// C function callback signature (`extern "C-unwind"` so `lua_error` can unwind cleanly across C frames).
pub type lua_CFunction = unsafe extern "C-unwind" fn(L: *mut lua_State) -> c_int;
/// Reader callback signature (`extern "C-unwind"` so `lua_load` catches errors raised inside custom readers).
pub type lua_Reader = unsafe extern "C-unwind" fn(
    L: *mut lua_State,
    ud: *mut c_void,
    sz: *mut usize,
) -> *const c_char;
pub type lua_Writer =
    unsafe extern "C" fn(L: *mut lua_State, p: *const c_void, sz: usize, ud: *mut c_void) -> c_int;
pub type lua_Alloc = unsafe extern "C" fn(
    ud: *mut c_void,
    ptr: *mut c_void,
    osize: usize,
    nsize: usize,
) -> *mut c_void;

pub const LUA_VERSION_NUM: c_int = 501;
pub const LUA_MULTRET: c_int = -1;

/* Pseudo-indices */
pub const LUA_REGISTRYINDEX: c_int = -10000;
pub const LUA_ENVIRONINDEX: c_int = -10001;
pub const LUA_GLOBALSINDEX: c_int = -10002;

#[inline]
#[must_use]
pub const fn lua_upvalueindex(i: c_int) -> c_int {
    LUA_GLOBALSINDEX - i
}

/* Thread / call status */
pub const LUA_OK: c_int = 0;
pub const LUA_YIELD: c_int = 1;
pub const LUA_ERRRUN: c_int = 2;
pub const LUA_ERRSYNTAX: c_int = 3;
pub const LUA_ERRMEM: c_int = 4;
pub const LUA_ERRERR: c_int = 5;
pub const LUA_ERRFILE: c_int = LUA_ERRERR + 1;

/* Basic types */
pub const LUA_TNONE: c_int = -1;
pub const LUA_TNIL: c_int = 0;
pub const LUA_TBOOLEAN: c_int = 1;
pub const LUA_TLIGHTUSERDATA: c_int = 2;
pub const LUA_TNUMBER: c_int = 3;
pub const LUA_TSTRING: c_int = 4;
pub const LUA_TTABLE: c_int = 5;
pub const LUA_TFUNCTION: c_int = 6;
pub const LUA_TUSERDATA: c_int = 7;
pub const LUA_TTHREAD: c_int = 8;

/* Minimum stack */
pub const LUA_MINSTACK: c_int = 20;
pub const LUAI_MAXSTACK: usize = 65500;

/* GC options */
pub const LUA_GCSTOP: c_int = 0;
pub const LUA_GCRESTART: c_int = 1;
pub const LUA_GCCOLLECT: c_int = 2;
pub const LUA_GCCOUNT: c_int = 3;
pub const LUA_GCCOUNTB: c_int = 4;
pub const LUA_GCSTEP: c_int = 5;
pub const LUA_GCSETPAUSE: c_int = 6;
pub const LUA_GCSETSTEPMUL: c_int = 7;

/* Reference constants */
pub const LUA_NOREF: c_int = -2;
pub const LUA_REFNIL: c_int = -1;

/* Debug hook events & masks */
pub const LUA_HOOKCALL: c_int = 0;
pub const LUA_HOOKRET: c_int = 1;
pub const LUA_HOOKLINE: c_int = 2;
pub const LUA_HOOKCOUNT: c_int = 3;
pub const LUA_HOOKTAILRET: c_int = 4;

pub const LUA_MASKCALL: c_int = 1 << LUA_HOOKCALL;
pub const LUA_MASKRET: c_int = 1 << LUA_HOOKRET;
pub const LUA_MASKLINE: c_int = 1 << LUA_HOOKLINE;
pub const LUA_MASKCOUNT: c_int = 1 << LUA_HOOKCOUNT;

pub type lua_Hook = unsafe extern "C" fn(L: *mut lua_State, ar: *mut lua_Debug);

/* Debug / buffer sizes matching luaconf.h */
pub const LUA_IDSIZE: usize = 60;
pub const LUAL_BUFFERSIZE: usize = 8192;

#[repr(C)]
pub struct lua_Debug {
    pub event: c_int,
    pub name: *const c_char,
    pub namewhat: *const c_char,
    pub what: *const c_char,
    pub source: *const c_char,
    pub currentline: c_int,
    pub nups: c_int,
    pub linedefined: c_int,
    pub lastlinedefined: c_int,
    pub short_src: [c_char; LUA_IDSIZE],
    pub i_ci: c_int,
}

#[repr(C)]
pub struct luaL_Reg {
    pub name: *const c_char,
    pub func: Option<lua_CFunction>,
}

#[repr(C)]
pub struct luaL_Buffer {
    pub p: *mut c_char,
    pub lvl: c_int,
    pub L: *mut lua_State,
    pub buffer: [c_char; LUAL_BUFFERSIZE],
}

/* luagee_capi.h extension types */
pub const LUAGEE_MATH_NATIVE: c_int = 0;
pub const LUAGEE_MATH_DETERMINISTIC: c_int = 1;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct luagee_Limits {
    pub struct_size: u32,
    pub fuel_per_call: u64,
    pub fuel_per_tick: u64,
    pub memory: usize,
    pub string_length: usize,
    pub call_depth: u32,
    pub syntax_depth: u32,
    pub pattern_depth: u32,
    pub function_upvalues: u8,
    pub module_size: usize,
    pub scripts_size: usize,
    pub module_count: u32,
    pub math_mode: c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct luagee_Keys {
    pub hash_k0: u64,
    pub hash_k1: u64,
    pub random_seed: u64,
}
