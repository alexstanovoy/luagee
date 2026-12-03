//! Lua 5.1 C-API ABI types and constants matching `include/{luaconf.h,lua.h,lauxlib.h,lualib.h,luagee_capi.h}`.

use core::ffi::{c_char, c_double, c_int, c_void};

use crate::state::lua_State;

/// Lua 5.1 floating-point number type (`double`, IEEE 754 binary64).
pub type lua_Number = c_double;
/// Lua 5.1 signed integer type (`ptrdiff_t`, matching `luaconf.h`).
pub type lua_Integer = isize;

/// C function callback signature (`extern "C-unwind"` so `lua_error` can unwind cleanly across C frames).
pub type lua_CFunction = unsafe extern "C-unwind" fn(L: *mut lua_State) -> c_int;
/// Reader callback signature (`extern "C-unwind"` so `lua_load` catches errors raised inside custom readers).
pub type lua_Reader = unsafe extern "C-unwind" fn(
    L: *mut lua_State,
    ud: *mut c_void,
    sz: *mut usize,
) -> *const c_char;
/// Writer callback signature (retained for Lua 5.1 header/ABI compatibility).
pub type lua_Writer =
    unsafe extern "C" fn(L: *mut lua_State, p: *const c_void, sz: usize, ud: *mut c_void) -> c_int;
/// Custom allocator callback signature stored by [`crate::lua_newstate`] / [`crate::lua_setallocf`].
pub type lua_Alloc = unsafe extern "C" fn(
    ud: *mut c_void,
    ptr: *mut c_void,
    osize: usize,
    nsize: usize,
) -> *mut c_void;

/// Lua version number (`501`, matching Lua 5.1).
pub const LUA_VERSION_NUM: c_int = 501;
/// Option for multiple returns in [`crate::lua_call`] and [`crate::lua_pcall`].
pub const LUA_MULTRET: c_int = -1;

/* Pseudo-indices */
/// Pseudo-index for the Lua registry table.
pub const LUA_REGISTRYINDEX: c_int = -10000;
/// Pseudo-index for the running C function's environment table.
pub const LUA_ENVIRONINDEX: c_int = -10001;
/// Pseudo-index for the thread's global environment table (`_G`).
pub const LUA_GLOBALSINDEX: c_int = -10002;

/// Computes the pseudo-index for the 1-based C-closure upvalue `i`.
#[inline]
#[must_use]
pub const fn lua_upvalueindex(i: c_int) -> c_int {
    LUA_GLOBALSINDEX - i
}

/* Thread / call status */
/// Status code indicating normal completion (no error).
pub const LUA_OK: c_int = 0;
/// Status code indicating that a coroutine yielded.
pub const LUA_YIELD: c_int = 1;
/// Status code indicating a runtime error (or non-memory sandbox limit during calls/resumes).
pub const LUA_ERRRUN: c_int = 2;
/// Status code indicating a syntax error (or rejected binary bytecode chunk).
pub const LUA_ERRSYNTAX: c_int = 3;
/// Status code indicating memory exhaustion (or a source-budget limit during loading).
pub const LUA_ERRMEM: c_int = 4;
/// Status code indicating an error while running the error handler function.
pub const LUA_ERRERR: c_int = 5;
/// Status code returned by [`crate::luaL_loadfile`] when opening or reading the host file fails.
pub const LUA_ERRFILE: c_int = LUA_ERRERR + 1;

/* Basic types */
/// Type tag for an invalid (non-existent) stack index.
pub const LUA_TNONE: c_int = -1;
/// Type tag for `nil`.
pub const LUA_TNIL: c_int = 0;
/// Type tag for booleans.
pub const LUA_TBOOLEAN: c_int = 1;
/// Type tag for light userdata pointers.
pub const LUA_TLIGHTUSERDATA: c_int = 2;
/// Type tag for numbers.
pub const LUA_TNUMBER: c_int = 3;
/// Type tag for strings.
pub const LUA_TSTRING: c_int = 4;
/// Type tag for tables.
pub const LUA_TTABLE: c_int = 5;
/// Type tag for functions (Lua or C).
pub const LUA_TFUNCTION: c_int = 6;
/// Type tag for full userdata.
pub const LUA_TUSERDATA: c_int = 7;
/// Type tag for coroutine threads.
pub const LUA_TTHREAD: c_int = 8;

/* Minimum stack */
/// Minimum Lua stack space guaranteed to a C function (`20` slots).
pub const LUA_MINSTACK: c_int = 20;
/// Maximum virtual C-stack depth per thread (`65500` slots).
pub const LUAI_MAXSTACK: usize = 65500;

/* GC options */
/// [`crate::lua_gc`] option: stop collector (sandbox no-op; returns `0`).
pub const LUA_GCSTOP: c_int = 0;
/// [`crate::lua_gc`] option: restart collector (sandbox no-op; returns `0`).
pub const LUA_GCRESTART: c_int = 1;
/// [`crate::lua_gc`] option: perform a full garbage-collection cycle and run pending finalizers.
pub const LUA_GCCOLLECT: c_int = 2;
/// [`crate::lua_gc`] option: return interpreter-accounted memory in KiB.
pub const LUA_GCCOUNT: c_int = 3;
/// [`crate::lua_gc`] option: return remainder bytes of interpreter-accounted memory modulo `1024`.
pub const LUA_GCCOUNTB: c_int = 4;
/// [`crate::lua_gc`] option: advance incremental garbage collection by one step.
pub const LUA_GCSTEP: c_int = 5;
/// [`crate::lua_gc`] option: set GC pause (sandbox no-op; returns `200`).
pub const LUA_GCSETPAUSE: c_int = 6;
/// [`crate::lua_gc`] option: set GC step multiplier (sandbox no-op; returns `200`).
pub const LUA_GCSETSTEPMUL: c_int = 7;

/* Reference constants */
/// Sentinel indicating no reference (used with [`crate::luaL_ref`] / [`crate::luaL_unref`]).
pub const LUA_NOREF: c_int = -2;
/// Sentinel reference returned by [`crate::luaL_ref`] for a `nil` value.
pub const LUA_REFNIL: c_int = -1;

/* Debug hook events & masks */
/// Debug hook event code for function calls (defined for Lua 5.1 header compatibility).
pub const LUA_HOOKCALL: c_int = 0;
/// Debug hook event code for function returns (defined for Lua 5.1 header compatibility).
pub const LUA_HOOKRET: c_int = 1;
/// Debug hook event code for line transitions (defined for Lua 5.1 header compatibility).
pub const LUA_HOOKLINE: c_int = 2;
/// Debug hook event code for instruction count (defined for Lua 5.1 header compatibility).
pub const LUA_HOOKCOUNT: c_int = 3;
/// Debug hook event code for tail returns (defined for Lua 5.1 header compatibility).
pub const LUA_HOOKTAILRET: c_int = 4;

/// Debug hook mask bit for [`LUA_HOOKCALL`].
pub const LUA_MASKCALL: c_int = 1 << LUA_HOOKCALL;
/// Debug hook mask bit for [`LUA_HOOKRET`].
pub const LUA_MASKRET: c_int = 1 << LUA_HOOKRET;
/// Debug hook mask bit for [`LUA_HOOKLINE`].
pub const LUA_MASKLINE: c_int = 1 << LUA_HOOKLINE;
/// Debug hook mask bit for [`LUA_HOOKCOUNT`].
pub const LUA_MASKCOUNT: c_int = 1 << LUA_HOOKCOUNT;

/// Debug hook callback signature (defined for Lua 5.1 header compatibility).
pub type lua_Hook = unsafe extern "C" fn(L: *mut lua_State, ar: *mut lua_Debug);

/* Debug / buffer sizes matching luaconf.h */
/// Buffer size for `lua_Debug::short_src` (`60` bytes, matching `luaconf.h`).
pub const LUA_IDSIZE: usize = 60;
/// Inline buffer size inside [`luaL_Buffer`] (`8192` bytes, matching `luaconf.h`).
pub const LUAL_BUFFERSIZE: usize = 8192;

/// Activation record populated by [`crate::lua_getstack`] and [`crate::lua_getinfo`].
#[repr(C)]
pub struct lua_Debug {
    /// Hook event code.
    pub event: c_int,
    /// Reasonable name for the function, or null if unavailable.
    pub name: *const c_char,
    /// Explains the `name` field (`""` when unavailable).
    pub namewhat: *const c_char,
    /// `"Lua"`, `"C"`, or `"main"`.
    pub what: *const c_char,
    /// Raw chunk source name (`@file`, `=name`, or `=[C]`).
    pub source: *const c_char,
    /// Current executing line (`-1` if unavailable).
    pub currentline: c_int,
    /// Number of upvalues of the function.
    pub nups: c_int,
    /// Line where the function definition starts (`0` for main chunk, `-1` for C).
    pub linedefined: c_int,
    /// Line where the function definition ends (`-1` for C).
    pub lastlinedefined: c_int,
    /// Printable NUL-terminated shortened source name.
    pub short_src: [c_char; LUA_IDSIZE],
    /// Private call-frame activation index populated by [`crate::lua_getstack`].
    pub i_ci: c_int,
}

/// Entry in a null-terminated C function array passed to [`crate::luaL_register`] / [`crate::luaL_openlib`].
#[repr(C)]
pub struct luaL_Reg {
    /// NUL-terminated function name, or null to terminate the array.
    pub name: *const c_char,
    /// C function pointer, or `None` for the sentinel entry.
    pub func: Option<lua_CFunction>,
}

/// String builder buffer manipulated by [`crate::luaL_buffinit`], [`crate::luaL_addlstring`],
/// [`crate::luaL_addstring`], [`crate::luaL_addchar`], [`crate::luaL_addvalue`], and [`crate::luaL_pushresult`].
#[repr(C)]
pub struct luaL_Buffer {
    /// Current write cursor inside `buffer`.
    pub p: *mut c_char,
    /// Number of intermediate strings pushed onto `L`'s stack.
    pub lvl: c_int,
    /// Owning Lua state.
    pub L: *mut lua_State,
    /// Inline staging buffer of [`LUAL_BUFFERSIZE`] bytes.
    pub buffer: [c_char; LUAL_BUFFERSIZE],
}

/* luagee_capi.h extension types */
/// [`luagee_Limits::math_mode`] value selecting platform `libm` transcendentals ([`luagee::MathMode::Native`]).
pub const LUAGEE_MATH_NATIVE: c_int = 0;
/// [`luagee_Limits::math_mode`] value selecting bit-exact portable transcendentals ([`luagee::MathMode::Deterministic`]).
pub const LUAGEE_MATH_DETERMINISTIC: c_int = 1;

/// C-ABI sandbox limits struct (`luagee_capi.h`).
///
/// Initialize via [`crate::luagee_default_limits`] so `struct_size` equals `size_of::<luagee_Limits>()`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct luagee_Limits {
    /// ABI size version tag; must equal `size_of::<luagee_Limits>() as u32`.
    pub struct_size: u32,
    /// Fuel units permitted per host call ([`luagee::Limits::fuel_per_call`]).
    pub fuel_per_call: u64,
    /// Fuel units permitted per host tick ([`luagee::Limits::fuel_per_tick`]).
    pub fuel_per_tick: u64,
    /// Interpreter-accounted heap cap in bytes ([`luagee::Limits::memory`]).
    pub memory: usize,
    /// Maximum string byte length ([`luagee::Limits::string_length`]).
    pub string_length: usize,
    /// Maximum Lua call-frame depth ([`luagee::Limits::call_depth`]).
    pub call_depth: u32,
    /// Maximum parser/compiler nesting depth ([`luagee::Limits::syntax_depth`]).
    pub syntax_depth: u32,
    /// Maximum pattern-matcher recursion depth ([`luagee::Limits::pattern_depth`]).
    pub pattern_depth: u32,
    /// Maximum upvalues per Lua function ([`luagee::Limits::function_upvalues`]).
    pub function_upvalues: u8,
    /// Maximum source size for one module in bytes ([`luagee::Limits::module_size`]).
    pub module_size: usize,
    /// Maximum total loaded source bytes per state ([`luagee::Limits::scripts_size`]).
    pub scripts_size: usize,
    /// Maximum number of modules loaded per state ([`luagee::Limits::module_count`]).
    pub module_count: u32,
    /// Transcendental math mode: [`LUAGEE_MATH_DETERMINISTIC`] or [`LUAGEE_MATH_NATIVE`].
    pub math_mode: c_int,
}

/// C-ABI SipHash key and `math.random` seed (`luagee_capi.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct luagee_Keys {
    /// First 64-bit word of the secret SipHash-1-3 key.
    pub hash_k0: u64,
    /// Second 64-bit word of the secret SipHash-1-3 key.
    pub hash_k1: u64,
    /// Initial seed for `math.random` (`xoshiro256**`).
    pub random_seed: u64,
}
