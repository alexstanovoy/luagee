/* The same C11 translation unit drives all three Lua 5.1 C API libraries. */
#include <inttypes.h>
#include <stdio.h>
#include <string.h>

#include "lauxlib.h"
#include "lualib.h"
#ifdef BENCH_LUAGEE
#include "luagee_capi.h"
#endif
#ifdef BENCH_LUAJIT
#include "luajit.h"
#endif

static int host_step(lua_State *state)
{
    lua_pushinteger(state, luaL_checkinteger(state, 1) + 3);
    return 1;
}

int main(int argc, char **argv)
{
#ifdef BENCH_LUAJIT
    if (argc != 2 || (strcmp(argv[1], "jit") && strcmp(argv[1], "interp"))) {
        return 2;
    }
#else
    (void)argv;
    if (argc != 1) {
        return 2;
    }
#endif
#ifdef BENCH_LUAGEE
    luagee_Limits limits;
    luagee_default_limits(&limits);
    limits.fuel_per_call = limits.fuel_per_tick = UINT64_C(1) << 40;
    lua_State *state = luagee_newstate_with_limits(&limits, NULL);
#else
    lua_State *state = luaL_newstate();
#endif
    if (!state) {
        return 1;
    }
    luaL_openlibs(state);
#ifdef BENCH_LUAJIT
    int mode = strcmp(argv[1], "interp") ? LUAJIT_MODE_ON : LUAJIT_MODE_OFF;
    if (!luaJIT_setmode(state, 0, LUAJIT_MODE_ENGINE | mode)) {
        lua_close(state);
        return 1;
    }
#endif
    lua_pushcfunction(state, host_step);
    lua_setglobal(state, "host_step");
    if (luaL_dostring(state, "local step = host_step; return function(x) return step(x) end")) {
        goto fail;
    }
#ifdef BENCH_LUAGEE
    luagee_reset_tick_fuel(state);
#endif
    uint64_t sum = 0;
    for (int i = 1; i <= 500000; ++i) {
        lua_pushvalue(state, 1);
        lua_pushinteger(state, i);
        if (lua_pcall(state, 1, 1, 0)) {
            goto fail;
        }
        sum = (sum + (uint64_t)lua_tointeger(state, -1)) % UINT64_C(1000000007);
        lua_pop(state, 1);
    }
    printf("%" PRIu64 "\n", sum);
#ifdef BENCH_LUAGEE
    fprintf(stderr, "fuel=%" PRIu64 "\n", luagee_fuel_used(state));
#endif
    lua_close(state);
    return 0;
fail:
    {
        const char *err = lua_tostring(state, -1);
        fprintf(stderr, "C API Lua error: %s\n", err ? err : "(non-string error)");
    }
    lua_close(state);
    return 1;
}
