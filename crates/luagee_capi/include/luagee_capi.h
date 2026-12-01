/*
 * luagee_capi.h — luagee-specific sandbox, fuel, memory, and determinism controls for C/C++/C#/Go hosts.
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

/* Fill `out` with luagee_capi defaults (Limits::DEFAULT with LUAGEE_MATH_DETERMINISTIC). */
LUA_API void       luagee_default_limits(luagee_Limits *out);

/* Create a new Lua state with explicit limits (NULL -> defaults) and keys (NULL -> deterministic defaults).
 * Returns NULL if limits are invalid or state creation fails. */
LUA_API lua_State *luagee_newstate_with_limits(const luagee_Limits *limits, const luagee_Keys *keys);

/* Update limits on an existing state. Returns 0 on success, non-zero if L/limits is NULL or limits are invalid. */
LUA_API int        luagee_set_limits(lua_State *L, const luagee_Limits *limits);

/* Copy current limits into `out`. Returns 0 on success, non-zero if L or out is NULL. */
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
