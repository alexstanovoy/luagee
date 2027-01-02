# `luagee_capi`

Lua 5.1 C-API (`cdylib` + `staticlib` + `rlib`, **126 exported C symbols**) over the `#![forbid(unsafe_code)]`, zero-dependency, sandboxed, deterministic [`luagee`](https://crates.io/crates/luagee) interpreter.

- **Strict safety boundary:** all `unsafe` FFI code is isolated inside `crates/luagee_capi`; `crates/luagee` remains `#![forbid(unsafe_code)]` with zero external runtime dependencies.
- **Zero external Rust dependencies:** depends only on `luagee` and Rust's `core`/`std` (building requires Rust 1.101+ and a C89-capable C compiler `cc` for the variadic shim `src/varargs.c`).
- **Deterministic by default:** `lua_newstate()` and `luaL_newstate()` start with `Limits::DEFAULT` and `MathMode::Deterministic` (bit-exact IEEE 754 binary64 transcendentals, insertion-ordered `pairs()`, seeded `math.random`). For untrusted scripts, pass secret SipHash keys via `luagee_newstate_with_limits` or `luagee_set_keys`.
- **Sandboxed:** no `io`, `os`, `ffi`, `jit`, `string.dump`, or bytecode loading; hard fuel, memory, string, and recursion bounds enforced on every call.
- **Real-world verified:** tested across GCC and Clang, `.so` and `.a`, `-fno-exceptions` and `-fexceptions`, strict C89 headers, and 5 upstream C-host suites (**OpenRA**, **Aergo**, **Luanti**, **RecoilEngine**, and **mpv**) with bit-identical golden SHA-256 parity against LuaJIT `-joff` and PUC Lua 5.1.5.

---

## Building & Linking from C

Build both shared (`libluagee_capi.so`) and static (`libluagee_capi.a`) libraries:

```sh
cargo build --release -p luagee_capi
```

Public headers live in `crates/luagee_capi/include/`:

- `luaconf.h` — Lua 5.1 ABI types (`double`, `ptrdiff_t`, `LUA_IDSIZE 60`, `LUAL_BUFFERSIZE 8192`)
- `lua.h` — Core Lua 5.1 C-API (`LUA_VERSION_NUM 501`, strict C89 compatible), standard macros, exported `lua_pushfstring` / `lua_pushvfstring`
- `lauxlib.h` — Auxiliary library (`luaL_*`, `luaL_Buffer`, standard macros, exported `luaL_error`, strict C89 compatible)
- `lualib.h` — Sandboxed standard library openers (`luaL_openlibs`, `luaopen_*`)
- `luagee_capi.h` — `luagee`-specific sandbox limits (`struct_size`-versioned `luagee_Limits`), SipHash/PRNG keys, fuel, and memory controls

### Dynamic linking (`libluagee_capi.so`)

```sh
cc -std=c11 -Icrates/luagee_capi/include main.c \
    -Ltarget/release -Wl,-rpath,target/release -lluagee_capi -lm -o main
```

### Static linking (`libluagee_capi.a`)

```sh
cc -std=c11 -Icrates/luagee_capi/include main.c \
    target/release/libluagee_capi.a -lpthread -ldl -lm -o main
```

### Minimal C Example

```c
#include <stdio.h>
#include "lua.h"
#include "lauxlib.h"
#include "lualib.h"
#include "luagee_capi.h"

int main(void) {
    luagee_Limits lim;
    luagee_default_limits(&lim);
    lim.fuel_per_call = 100000;
    lim.memory = 4 * 1024 * 1024;

    luagee_Keys keys = { 0x0123456789abcdefULL, 0xfedcba9876543210ULL, 42ULL };
    lua_State *L = luagee_newstate_with_limits(&lim, &keys);
    luaL_openlibs(L);

    if (luaL_dostring(L, "return math.sin(1.0)") == LUA_OK) {
        printf("sin(1.0) = %.17g (fuel=%llu, mem=%zu)\n",
               lua_tonumber(L, -1),
               (unsigned long long)luagee_fuel_used(L),
               luagee_memory_used(L));
    }
    lua_close(L);
    return 0;
}
```

---

## Error & Unwinding Model (`lua_error` / `luaL_error`)

In Lua 5.1, `lua_error(L)` and `luaL_error(L, ...)` never return and transfer control to the nearest `lua_pcall` / `lua_cpcall` / Lua `pcall` boundary. Using C `longjmp` over Rust frames would be undefined behavior.

Instead, `luagee_capi` uses **`extern "C-unwind"`** (RFC 2945) with private unwind payloads (`LuaRaise` / `LuaLimitRaise`) caught strictly at Rust `catch_unwind` boundaries:

1. **Inside a `lua_CFunction` invoked by Lua:** `lua_error` unwinds across the C callback frame back into `luagee_capi`'s trampoline `catch_unwind` — *before* returning to `luagee`. The trampoline converts `LuaRaise` into a normal `Err(LuaError::Runtime)` (or `LuaLimitRaise` into `Err(LuaError::Limit)`), so no Rust panic ever crosses `luagee`'s `UnwindScope` or retires the interpreter.
2. **Inside `lua_cpcall`:** `catch_unwind` catches `LuaRaise` / `LuaLimitRaise` and returns `LUA_ERRRUN` or `LUA_ERRMEM` with the error object on top of the stack.
3. **Outside any protected boundary (`protected_depth == 0`):** invokes the panic handler registered with `lua_atpanic` (if any), prints the error to `stderr`, and calls `abort()` cleanly — no Rust panic ever leaks across `extern "C"` into a C caller.
4. **Silent hook:** a one-time panic hook wrapper suppresses Rust's default stderr panic output solely for `LuaRaise` and `LuaLimitRaise`, leaving genuine Rust panics untouched.
5. **Limit errors (`luagee::Error::Limit`):** During calls and resumes (`lua_pcall`, `lua_cpcall`, `lua_resume`), `Limit::Memory` maps to `LUA_ERRMEM` (using a pre-interned `"not enough memory"` string so OOM reporting needs zero allocation) and fuel/source limits map to `LUA_ERRRUN` with a descriptive message on the stack. During source loading (`lua_load`, `luaL_loadbuffer`, `luaL_loadstring`, `luaL_loadfile`), all limit errors (`Memory`, `ModuleSize`, `ScriptsSize`, `ModuleCount`) map to `LUA_ERRMEM` with a descriptive message on the stack. Lua's own `pcall` cannot catch `Limit` errors.

Tested under both GCC and Clang with `-fno-exceptions` and `-fexceptions`, linked both dynamically and statically (`tools/capi_test.sh`).

---

## `luagee_capi.h` Extensions

| Symbol | Purpose |
|---|---|
| `luagee_default_limits(out)` | Populates `luagee_Limits` (`struct_size = sizeof(luagee_Limits)`) with `Limits::DEFAULT` and `LUAGEE_MATH_DETERMINISTIC`. |
| `luagee_newstate_with_limits(limits, keys)` | Creates a new `lua_State` with `struct_size`-validated limits and SipHash / PRNG keys (`NULL` selects defaults). |
| `luagee_set_limits(L, limits)` | Validates `struct_size` and updates fuel, memory, depth, source, and `math_mode` limits on a live state. |
| `luagee_get_limits(L, out)` | Validates `out->struct_size` and reads the current limits into `out`. |
| `luagee_set_keys(L, keys)` | Updates `math.random` seed and re-keys SipHash in place across all live strings and tables. |
| `luagee_memory_used(L)` | Returns interpreter-accounted heap memory in bytes. |
| `luagee_fuel_used(L)` | Returns fuel units spent in the current tick (including in-progress callbacks). |
| `luagee_reset_tick_fuel(L)` | Refills the current tick's fuel budget back to `fuel_per_tick` (`Lua::begin_tick`). |

---

## Covered Lua 5.1 C-API Surface (126 Exported Symbols)

| Category | Exported Symbols / Header Macros |
|---|---|
| **Lifecycle** | `lua_newstate`, `luaL_newstate`, `lua_close`, `lua_newthread`, `lua_atpanic`, `lua_getallocf`, `lua_setallocf`, `lua_open` |
| **Stack** | `lua_gettop`, `lua_settop`, `lua_pushvalue`, `lua_remove`, `lua_insert`, `lua_replace`, `lua_checkstack`, `lua_xmove`, `lua_pop` |
| **Access & Predicates** | `lua_type`, `lua_typename`, `lua_isnumber`, `lua_isstring`, `lua_iscfunction`, `lua_isuserdata`, `lua_isfunction`, `lua_istable`, `lua_islightuserdata`, `lua_isnil`, `lua_isboolean`, `lua_isthread`, `lua_isnone`, `lua_isnoneornil`, `lua_equal`, `lua_rawequal`, `lua_lessthan`, `lua_tonumber`, `lua_tointeger`, `lua_toboolean`, `lua_tolstring`, `lua_tostring`, `lua_objlen`, `lua_strlen`, `lua_tocfunction`, `lua_touserdata`, `lua_tothread`, `lua_topointer` |
| **Push** | `lua_pushnil`, `lua_pushnumber`, `lua_pushinteger`, `lua_pushlstring`, `lua_pushstring`, `lua_pushliteral`, `lua_pushcclosure`, `lua_pushcfunction`, `lua_pushboolean`, `lua_pushlightuserdata`, `lua_pushthread`, `lua_pushfstring`, `lua_pushvfstring` |
| **Tables, Userdata, Metatables & Env** | `lua_gettable`, `lua_getfield`, `lua_getglobal`, `lua_rawget`, `lua_rawgeti`, `lua_createtable`, `lua_newtable`, `lua_newuserdata`, `lua_getmetatable`, `lua_getfenv`, `lua_settable`, `lua_setfield`, `lua_setglobal`, `lua_rawset`, `lua_rawseti`, `lua_setmetatable`, `lua_setfenv`, `lua_next`, `lua_concat`, `lua_register`, `lua_getregistry` |
| **Load, Call, Coroutines, GC, Errors** | `lua_load`, `lua_call`, `lua_pcall`, `lua_cpcall`, `lua_yield`, `lua_resume`, `lua_status`, `lua_gc`, `lua_getgccount`, `lua_error` |
| **Debug & Upvalues** | `lua_getstack`, `lua_getinfo`, `lua_getupvalue`, `lua_setupvalue`, `lua_upvalueindex(i)` |
| **Auxlib (`lauxlib.h`)** | `luaL_loadbuffer`, `luaL_loadstring`, `luaL_loadfile`, `luaL_dostring`, `luaL_dofile`, `luaL_ref`, `luaL_unref`, `luaL_newmetatable`, `luaL_getmetatable`, `luaL_checkudata`, `luaL_checklstring`, `luaL_checkstring`, `luaL_optlstring`, `luaL_optstring`, `luaL_checknumber`, `luaL_optnumber`, `luaL_checkinteger`, `luaL_optinteger`, `luaL_checkint`, `luaL_optint`, `luaL_checklong`, `luaL_optlong`, `luaL_checkstack`, `luaL_checktype`, `luaL_checkany`, `luaL_checkoption`, `luaL_argcheck`, `luaL_argerror`, `luaL_typerror`, `luaL_typename`, `luaL_where`, `luaL_error`, `luaL_register`, `luaL_openlib`, `luaL_findtable`, `luaL_getmetafield`, `luaL_callmeta`, `luaL_gsub`, `luaL_opt`, `luaL_buffinit`, `luaL_prepbuffer`, `luaL_addlstring`, `luaL_addstring`, `luaL_addchar`, `luaL_addvalue`, `luaL_addsize`, `luaL_pushresult` |
| **Sandboxed Stdlib (`lualib.h`)** | `luaL_openlibs`, `luaopen_base`, `luaopen_table`, `luaopen_string`, `luaopen_math`, `luaopen_debug`, `luaopen_package`, `luaopen_bit`, `luaopen_utf8` |

### Notable Sandbox & Dialect Notes

- **`lua_newuserdata` alignment:** buffers are 16-byte aligned and uniquely allocated even for `sz == 0`, with their size accounted against `Limits::memory`.
- **`lua_pushlightuserdata`:** pointer-value equality (`==`, `rawequal`, table/registry keys) is preserved via weak generation-checked interning without pinning collected pointers.
- **Weak tables & finalizers:** weak tables (`__mode = "k"`, `"v"`, `"kv"`) use deterministic ephemeron semantics for weak keys; userdata `__gc` finalizers run deterministically in reverse creation order on GC collection and `lua_close` under bounded fuel and memory limits.
- **No bytecode loading:** `lua_load` / `luaL_loadbuffer` / `luaL_loadfile` accept Lua source text only (rejecting `\x1bLua` bytecode with `LUA_ERRSYNTAX`).
- **No `io` / `os`:** `luaL_openlibs` opens only `luagee`'s sandboxed libraries (`base`, `coroutine`, `package`, `table`, `string`, `math`, `debug`, `bit`, `utf8`). `luaL_loadfile` is a host-only C helper that reads a host path (Lua scripts' `loadfile` routes strictly through `luagee`'s `Loader`, never raw filesystem paths).
- **Custom allocators:** `lua_newstate(f, ud)` / `lua_setallocf` store `(f, ud)` for `lua_getallocf`, while actual heap allocation and accounting remain under `luagee`'s deterministic memory cap.
