/*
 * luagee_capi.h -- luagee-specific sandbox, fuel, memory, and determinism controls for C/C++/C#/Go hosts.
 *
 * ABI versioning contract:
 *   `luagee_Limits.struct_size` MUST be set to `(uint32_t)sizeof(luagee_Limits)` (automatically
 *   initialized by `luagee_default_limits`) before passing a `luagee_Limits *` to
 *   `luagee_newstate_with_limits`, `luagee_set_limits`, or `luagee_get_limits`. Calls with a
 *   mismatched `struct_size` are rejected cleanly (returning NULL or non-zero).
 *
 * Error propagation & sandbox notes:
 *   Error-raising Lua C-API functions (`lua_error`, `luaL_error`, etc.) unwind via the platform
 *   `extern "C-unwind"` ABI rather than C `longjmp`; see `lua.h` for details. Bytecode emission/loading
 *   (`lua_dump`, `\x1bLua` chunks), debug hooks (`lua_sethook`), and host OS/IO libraries (`luaopen_io`,
 *   `luaopen_os`) are intentionally omitted in favor of the deterministic sandbox controls below.
 *
 * Fuel near the memory limit:
 *   A C API function that finds no room collects garbage first. What made the garbage has paid for that, but a
 *   collection that frees less than a sixteenth of what stays costs the running call one fuel per 128 bytes that
 *   stay, so a script cannot hold its memory at the limit and have one with each call of C for nothing.
 */

#ifndef luagee_capi_h
#define luagee_capi_h

#include <stddef.h>
#include <stdint.h>

#include "lua.h"

#ifdef __cplusplus
extern "C" {
#endif

#define LUAGEE_MATH_NATIVE        0
#define LUAGEE_MATH_DETERMINISTIC 1

typedef struct luagee_Limits {
    uint32_t struct_size; /* Must equal sizeof(luagee_Limits); set by luagee_default_limits(). */
    uint64_t fuel_per_call;
    uint64_t fuel_per_tick;
    size_t   memory;
    size_t   string_length;
    uint32_t call_depth;
    uint32_t syntax_depth;
    uint32_t pattern_depth;
    uint8_t  function_upvalues;
    size_t   module_size;
    size_t   scripts_size;
    uint32_t module_count;
    int      math_mode; /* LUAGEE_MATH_NATIVE or LUAGEE_MATH_DETERMINISTIC */
} luagee_Limits;

typedef struct luagee_Keys {
    uint64_t hash_k0;
    uint64_t hash_k1;
    uint64_t random_seed;
} luagee_Keys;

/* Fill `out` with luagee_capi defaults (setting `out->struct_size = sizeof(luagee_Limits)`,
 * Limits::DEFAULT, and LUAGEE_MATH_DETERMINISTIC). */
LUA_API void       luagee_default_limits(luagee_Limits *out);

/* Create a new Lua state with explicit limits (NULL -> defaults) and keys (NULL -> deterministic defaults).
 * When `limits` is non-NULL, `limits->struct_size` must equal `sizeof(luagee_Limits)`.
 * Returns NULL if limits are invalid, `struct_size` mismatches, or state creation fails. */
LUA_API lua_State *luagee_newstate_with_limits(const luagee_Limits *limits, const luagee_Keys *keys);

/* Update limits on an existing state. `limits->struct_size` must equal `sizeof(luagee_Limits)`.
 * Returns 0 on success, non-zero if L/limits is NULL, `struct_size` mismatches, or limits are invalid. */
LUA_API int        luagee_set_limits(lua_State *L, const luagee_Limits *limits);

/* Copy current limits into `out`. Caller must initialize `out->struct_size = sizeof(luagee_Limits)`
 * (e.g. via `luagee_default_limits(out)`). Returns 0 on success, non-zero if L/out is NULL or
 * `out->struct_size` mismatches. */
LUA_API int        luagee_get_limits(lua_State *L, luagee_Limits *out);

/* Update table/string SipHash keys and math.random seed. Returns 0 on success, non-zero if L or keys is NULL. */
LUA_API int        luagee_set_keys(lua_State *L, const luagee_Keys *keys);

/* Accounted heap memory usage in bytes (0 if L is NULL). */
LUA_API size_t     luagee_memory_used(lua_State *L);

/* Fuel spent in the current tick (including any in-progress call; 0 if L is NULL). */
LUA_API uint64_t   luagee_fuel_used(lua_State *L);

/* Reset the tick fuel budget back to `fuel_per_tick` (equivalent to luagee::Lua::begin_tick). */
LUA_API void       luagee_reset_tick_fuel(lua_State *L);

#ifdef __cplusplus
}
#endif

#endif /* luagee_capi_h */
