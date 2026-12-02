/*
 * c_smoke.c — Real C11 integration test compiled with cc/gcc against include/{lua.h,lauxlib.h,lualib.h,luagee_capi.h}
 * and linked both dynamically (libluagee_capi.so) and statically (libluagee_capi.a), with and without -fexceptions.
 */

#include <assert.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "lua.h"
#include "lauxlib.h"
#include "lualib.h"
#include "luagee_capi.h"

#define VEC2_MT "luagee.Vec2"

typedef struct Vec2 {
    double x;
    double y;
} Vec2;

static int reg_key_sentinel = 0;

static int vec2_new(lua_State *L) {
    double x = luaL_checknumber(L, 1);
    double y = luaL_checknumber(L, 2);
    Vec2 *v = (Vec2 *)lua_newuserdata(L, sizeof(Vec2));
    v->x = x;
    v->y = y;
    luaL_getmetatable(L, VEC2_MT);
    lua_setmetatable(L, -2);
    return 1;
}

static int vec2_add(lua_State *L) {
    Vec2 *a = (Vec2 *)luaL_checkudata(L, 1, VEC2_MT);
    Vec2 *b = (Vec2 *)luaL_checkudata(L, 2, VEC2_MT);
    Vec2 *out = (Vec2 *)lua_newuserdata(L, sizeof(Vec2));
    out->x = a->x + b->x;
    out->y = a->y + b->y;
    luaL_getmetatable(L, VEC2_MT);
    lua_setmetatable(L, -2);
    return 1;
}

static int vec2_index(lua_State *L) {
    Vec2 *v = (Vec2 *)luaL_checkudata(L, 1, VEC2_MT);
    const char *k = luaL_checkstring(L, 2);
    if (strcmp(k, "x") == 0) {
        lua_pushnumber(L, v->x);
        return 1;
    }
    if (strcmp(k, "y") == 0) {
        lua_pushnumber(L, v->y);
        return 1;
    }
    if (strcmp(k, "len2") == 0) {
        lua_pushnumber(L, v->x * v->x + v->y * v->y);
        return 1;
    }
    lua_pushnil(L);
    return 1;
}

static int vec2_tostring(lua_State *L) {
    Vec2 *v = (Vec2 *)luaL_checkudata(L, 1, VEC2_MT);
    lua_pushfstring(L, "Vec2(%.1f, %.1f)", v->x, v->y);
    return 1;
}

static int closure_acc(lua_State *L) {
    lua_Integer acc = lua_tointeger(L, lua_upvalueindex(1));
    lua_Integer delta = luaL_optinteger(L, 1, 1);
    acc += delta;
    lua_pushinteger(L, acc);
    lua_replace(L, lua_upvalueindex(1));
    lua_pushinteger(L, acc);
    return 1;
}

static int c_throw_formatted(lua_State *L) {
    int code = luaL_checkint(L, 1);
    return luaL_error(L, "c_error_code=%d name=%s", code, "vec_fail");
}

static int c_reentrant_call(lua_State *L) {
    lua_Integer depth = luaL_checkinteger(L, 1);
    if (depth <= 0) {
        return luaL_error(L, "deep_boom:%d", 42);
    }
    lua_getglobal(L, "lua_reenter");
    lua_pushinteger(L, depth - 1);
    int rc = lua_pcall(L, 1, 1, 0);
    if (rc != LUA_OK) {
        /* Re-throw caught inner error cleanly through C frame! */
        return lua_error(L);
    }
    return 1;
}

static int c_yield_doubled(lua_State *L) {
    lua_Integer x = luaL_checkinteger(L, 1);
    lua_pushinteger(L, x * 2);
    return lua_yield(L, 1);
}

static int c_build_buf(lua_State *L) {
    luaL_Buffer b;
    luaL_buffinit(L, &b);
    luaL_addstring(&b, "head:");
    for (int i = 0; i < 10000; ++i) {
        luaL_addchar(&b, 'A');
    }
    luaL_addlstring(&b, ":tail", 5);
    luaL_pushresult(&b);
    return 1;
}

static uint64_t double_bits(double d) {
    uint64_t u = 0;
    memcpy(&u, &d, sizeof(u));
    return u;
}

static void test_core_c_integration(void) {
    lua_State *L = luaL_newstate();
    assert(L != NULL);
    luaL_openlibs(L);

    /* Sandbox check: no io/os, utf8 & string.buffer & table extensions available */
    assert(luaL_dostring(L,
        "local sb = require('string.buffer')\n"
        "local nkeys = require('table.nkeys')\n"
        "local b = sb.new():put('hi', 42)\n"
        "return io, os, _VERSION, utf8.len(utf8.char(0x41, 0x20AC, 0x1F600)), nkeys({a=1, 10}), b:tostring()\n"
    ) == LUA_OK);
    assert(lua_isnil(L, 1));
    assert(lua_isnil(L, 2));
    assert(strcmp(lua_tostring(L, 3), "Lua 5.1") == 0);
    assert(lua_tointeger(L, 4) == 3);
    assert(lua_tointeger(L, 5) == 2);
    assert(strcmp(lua_tostring(L, 6), "hi42") == 0);
    lua_settop(L, 0);

    /* Explicit selective luaopen_utf8 on a fresh state */
    {
        lua_State *Lu = luaL_newstate();
        assert(Lu != NULL);
        assert(luaopen_utf8(Lu) == 1);
        assert(lua_istable(Lu, -1));
        lua_pop(Lu, 1);
        assert(luaL_dostring(Lu, "return utf8.codepoint(utf8.char(0x20AC))") == LUA_OK);
        assert(lua_tointeger(Lu, -1) == 0x20AC);
        lua_close(Lu);
    }

    /* Register Vec2 metatable and library */
    assert(luaL_newmetatable(L, VEC2_MT) == 1);
    lua_pushcfunction(L, vec2_add);
    lua_setfield(L, -2, "__add");
    lua_pushcfunction(L, vec2_index);
    lua_setfield(L, -2, "__index");
    lua_pushcfunction(L, vec2_tostring);
    lua_setfield(L, -2, "__tostring");
    lua_pop(L, 1);

    static const luaL_Reg funcs[] = {
        {"vec2", vec2_new},
        {"throw_fmt", c_throw_formatted},
        {"reenter", c_reentrant_call},
        {"cyield2", c_yield_doubled},
        {"build_buf", c_build_buf},
        {NULL, NULL}
    };
    luaL_register(L, "host", funcs);
    lua_pop(L, 1);

    /* C closure with upvalue */
    lua_pushinteger(L, 10);
    lua_pushcclosure(L, closure_acc, 1);
    lua_setglobal(L, "acc");

    /* Light userdata key in LUA_REGISTRYINDEX */
    lua_pushlightuserdata(L, &reg_key_sentinel);
    lua_pushstring(L, "registry_secret");
    lua_settable(L, LUA_REGISTRYINDEX);
    lua_gc(L, LUA_GCCOLLECT, 0);
    lua_pushlightuserdata(L, &reg_key_sentinel);
    lua_gettable(L, LUA_REGISTRYINDEX);
    assert(strcmp(lua_tostring(L, -1), "registry_secret") == 0);
    lua_pop(L, 1);

    /* Exercise Vec2 userdata + metamethods + C closure */
    assert(luaL_dostring(L,
        "local a = host.vec2(3, 4)\n"
        "local b = host.vec2(1, 2)\n"
        "local c = a + b\n"
        "return c.x, c.y, c.len2, tostring(c), acc(5), acc(7)\n"
    ) == LUA_OK);
    assert(lua_tonumber(L, 1) == 4.0);
    assert(lua_tonumber(L, 2) == 6.0);
    assert(lua_tonumber(L, 3) == 52.0);
    assert(strcmp(lua_tostring(L, 4), "Vec2(4.0, 6.0)") == 0);
    assert(lua_tointeger(L, 5) == 15);
    assert(lua_tointeger(L, 6) == 22);
    lua_settop(L, 0);

    /* luaL_ref across GC */
    assert(luaL_dostring(L, "return { label = 'pinned_ref' }") == LUA_OK);
    int r = luaL_ref(L, LUA_REGISTRYINDEX);
    assert(r > 0);
    lua_gc(L, LUA_GCCOLLECT, 0);
    lua_rawgeti(L, LUA_REGISTRYINDEX, r);
    lua_getfield(L, -1, "label");
    assert(strcmp(lua_tostring(L, -1), "pinned_ref") == 0);
    lua_settop(L, 0);
    luaL_unref(L, LUA_REGISTRYINDEX, r);

    /* luaL_Buffer > LUAL_BUFFERSIZE */
    assert(luaL_dostring(L, "return host.build_buf()") == LUA_OK);
    size_t blen = 0;
    const char *bstr = lua_tolstring(L, -1, &blen);
    assert(blen == 10010);
    assert(strncmp(bstr, "head:AAAA", 9) == 0);
    assert(strcmp(bstr + blen - 5, ":tail") == 0);
    lua_settop(L, 0);

    /* luaL_error inside C callback caught cleanly by lua_pcall (and luaL_dostring!) */
    assert(luaL_loadstring(L, "return host.throw_fmt(77)") == LUA_OK);
    int rc = lua_pcall(L, 0, LUA_MULTRET, 0);
    assert(rc == LUA_ERRRUN);
    assert(strstr(lua_tostring(L, -1), "c_error_code=77 name=vec_fail") != NULL);
    lua_pop(L, 1);

    /* luaL_dostring returns non-zero (1) on error */
    assert(luaL_dostring(L, "return host.throw_fmt(88)") != 0);
    assert(strstr(lua_tostring(L, -1), "c_error_code=88 name=vec_fail") != NULL);
    lua_pop(L, 1);

    /* Deep nested reentrant C -> lua_pcall -> Lua -> C -> luaL_error */
    assert(luaL_dostring(L, "function lua_reenter(n) return host.reenter(n) end") == LUA_OK);
    lua_getglobal(L, "lua_reenter");
    lua_pushinteger(L, 5);
    rc = lua_pcall(L, 1, 1, 0);
    assert(rc == LUA_ERRRUN);
    assert(strstr(lua_tostring(L, -1), "deep_boom:42") != NULL);
    lua_pop(L, 1);

    /* Coroutine yield from C function */
    lua_State *co = lua_newthread(L);
    assert(luaL_loadstring(co, "local r = host.cyield2(21); return r + 1") == LUA_OK);
    assert(lua_resume(co, 0) == LUA_YIELD);
    assert(lua_status(co) == LUA_YIELD);
    assert(lua_tointeger(co, 1) == 42);
    lua_settop(co, 0);
    lua_pushinteger(co, 99);
    assert(lua_resume(co, 1) == LUA_OK);
    assert(lua_status(co) == LUA_OK);
    assert(lua_tointeger(co, 1) == 100);
    lua_settop(L, 0);

    lua_close(L);
}

static void test_limits_and_determinism(void) {
    luagee_Limits lim;
    luagee_default_limits(&lim);
    assert(lim.math_mode == LUAGEE_MATH_DETERMINISTIC);
    lim.fuel_per_call = 5000;
    lim.fuel_per_tick = 20000;
    lim.memory = 256 * 1024;

    luagee_Keys k1 = {0x1111222233334444ULL, 0x5555666677778888ULL, 42ULL};
    luagee_Keys k2 = {0xAABBCCDDEEFF0011ULL, 0x9988776655443322ULL, 42ULL};

    lua_State *L1 = luagee_newstate_with_limits(&lim, &k1);
    lua_State *L2 = luagee_newstate_with_limits(&lim, &k2);
    assert(L1 != NULL && L2 != NULL);
    luaL_openlibs(L1);
    luaL_openlibs(L2);

    const char *script =
        "local t = {}\n"
        "t.k3 = 30; t.k1 = 10; t.k2 = 20\n"
        "local out = {}\n"
        "for k, v in pairs(t) do out[#out+1] = k .. ':' .. v end\n"
        "return math.sin(1.0), math.cos(1.0), table.concat(out, ',')\n";

    assert(luaL_dostring(L1, script) == LUA_OK);
    assert(luaL_dostring(L2, script) == LUA_OK);

    assert(double_bits(lua_tonumber(L1, 1)) == double_bits(lua_tonumber(L2, 1)));
    assert(double_bits(lua_tonumber(L1, 2)) == double_bits(lua_tonumber(L2, 2)));
    assert(strcmp(lua_tostring(L1, 3), "k3:30,k1:10,k2:20") == 0);
    assert(strcmp(lua_tostring(L1, 3), lua_tostring(L2, 3)) == 0);
    lua_settop(L1, 0);
    lua_settop(L2, 0);

    assert(luagee_memory_used(L1) > 0);
    assert(luagee_fuel_used(L1) > 0);
    luagee_reset_tick_fuel(L1);
    assert(luagee_fuel_used(L1) == 0);

    /* Infinite loop interrupted by fuel_per_call */
    assert(luaL_loadstring(L1, "while true do end") == LUA_OK);
    int rc = lua_pcall(L1, 0, LUA_MULTRET, 0);
    assert(rc == LUA_ERRRUN);
    assert(strstr(lua_tostring(L1, -1), "fuel") != NULL);
    lua_pop(L1, 1);

    /* Memory cap interrupted cleanly with LUA_ERRMEM */
    lim.fuel_per_call = 500000;
    lim.fuel_per_tick = 2000000;
    assert(luagee_set_limits(L1, &lim) == 0);
    luagee_reset_tick_fuel(L1);
    assert(luaL_loadstring(L1, "local t = {}; for i = 1, 50000 do t[i] = string.rep('z', 64) end") == LUA_OK);
    rc = lua_pcall(L1, 0, LUA_MULTRET, 0);
    assert(rc == LUA_ERRMEM);
    assert(strcmp(lua_tostring(L1, -1), "not enough memory") == 0);
    lua_pop(L1, 1);

    /* Interpreter stays usable after both fuel and memory limits! */
    assert(luaL_dostring(L1, "return 6 * 7") == LUA_OK);
    assert(lua_tointeger(L1, -1) == 42);

    lua_close(L1);
    lua_close(L2);
}

int main(void) {
    test_core_c_integration();
    test_limits_and_determinism();
    printf("c_smoke: ALL TESTS PASSED\n");
    return 0;
}
