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
#define RES_MT "luagee.Resource"

typedef struct Vec2 {
    double x;
    double y;
} Vec2;

typedef struct Resource {
    int id;
    int throw_on_gc;
    int reenter_gc;
} Resource;

static int g_gc_log[32];
static int g_gc_log_len = 0;

static int resource_new(lua_State *L) {
    int id = (int)luaL_checkinteger(L, 1);
    int throw_on_gc = lua_toboolean(L, 2);
    int reenter_gc = lua_toboolean(L, 3);
    Resource *r = (Resource *)lua_newuserdata(L, sizeof(Resource));
    r->id = id;
    r->throw_on_gc = throw_on_gc;
    r->reenter_gc = reenter_gc;
    luaL_getmetatable(L, RES_MT);
    lua_setmetatable(L, -2);
    return 1;
}

static int resource_gc(lua_State *L) {
    Resource *r = (Resource *)lua_touserdata(L, 1);
    assert(r != NULL);
    if (g_gc_log_len < 32) {
        g_gc_log[g_gc_log_len++] = r->id;
    }
    /* Mutate a global and allocate inside C __gc finalizer */
    lua_getglobal(L, "gc_seen");
    if (lua_istable(L, -1)) {
        int n = (int)lua_objlen(L, -1);
        lua_pushfstring(L, "r%d", r->id);
        lua_rawseti(L, -2, n + 1);
    }
    lua_pop(L, 1);
    if (r->reenter_gc) {
        lua_gc(L, LUA_GCCOLLECT, 0);
    }
    if (r->throw_on_gc) {
        return luaL_error(L, "c_gc_boom:%d", r->id);
    }
    return 0;
}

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
    lua_pushfstring(L, "Vec2(%f, %f)", v->x, v->y);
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
    assert(strcmp(lua_tostring(L, 4), "Vec2(4, 6)") == 0);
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

static void test_userdata_gc_and_lua_close(void) {
    g_gc_log_len = 0;
    lua_State *L = luaL_newstate();
    assert(L != NULL);
    luaL_openlibs(L);

    assert(luaL_newmetatable(L, RES_MT) == 1);
    lua_pushcfunction(L, resource_gc);
    lua_setfield(L, -2, "__gc");
    lua_pop(L, 1);

    lua_pushcfunction(L, resource_new);
    lua_setglobal(L, "make_res");

    /* 1. Reverse creation order on explicit collectgarbage() + C __gc reading lua_touserdata & mutating globals */
    assert(luaL_dostring(L,
        "gc_seen = {}\n"
        "do\n"
        "  local a = make_res(10)\n"
        "  local b = make_res(20)\n"
        "  local c = make_res(30)\n"
        "end\n"
        "collectgarbage()\n"
        "assert(#gc_seen == 3 and gc_seen[1] == 'r30' and gc_seen[2] == 'r20' and gc_seen[3] == 'r10')\n"
    ) == LUA_OK);
    assert(g_gc_log_len == 3);
    assert(g_gc_log[0] == 30 && g_gc_log[1] == 20 && g_gc_log[2] == 10);

    /* 2. Reentrant lua_gc(LUA_GCCOLLECT) inside C __gc finalizer */
    g_gc_log_len = 0;
    assert(luaL_dostring(L,
        "gc_seen = {}\n"
        "do\n"
        "  local a = make_res(100, false, false)\n"
        "  local b = make_res(200, false, true)\n"
        "end\n"
        "collectgarbage()\n"
        "assert(#gc_seen == 2 and gc_seen[1] == 'r200' and gc_seen[2] == 'r100')\n"
    ) == LUA_OK);
    assert(g_gc_log_len == 2);
    assert(g_gc_log[0] == 200 && g_gc_log[1] == 100);

    /* 3. C __gc calling luaL_error caught cleanly by lua_pcall */
    g_gc_log_len = 0;
    assert(luaL_loadstring(L,
        "do\n"
        "  local a = make_res(1, false, false)\n"
        "  local b = make_res(2, true, false)\n"
        "end\n"
        "collectgarbage()\n"
    ) == LUA_OK);
    int rc = lua_pcall(L, 0, 0, 0);
    assert(rc == LUA_ERRRUN);
    assert(strstr(lua_tostring(L, -1), "c_gc_boom:2") != NULL);
    lua_pop(L, 1);
    assert(g_gc_log_len == 1 && g_gc_log[0] == 2);
    /* Remaining finalizer (id=1) stays rooted and runs on next lua_gc */
    lua_gc(L, LUA_GCCOLLECT, 0);
    assert(g_gc_log_len == 2 && g_gc_log[1] == 1);

    /* 4. Live userdata (both C __gc and Lua __gc) finalized in reverse creation order on lua_close */
    g_gc_log_len = 0;
    assert(luaL_dostring(L,
        "gc_seen = {}\n"
        "keep_close = {\n"
        "  make_res(11, false, false),\n"
        "  make_res(22, true, false),\n"
        "  make_res(33, false, false),\n"
        "}\n"
        "local p = newproxy(true)\n"
        "getmetatable(p).__gc = function(o) keep_close.lua_closed = true end\n"
        "keep_close.p = p\n"
    ) == LUA_OK);
    lua_close(L);
    /* Even though id=22 throws in __gc during lua_close, id=33, 22, 11 ALL execute in LIFO order */
    assert(g_gc_log_len == 3);
    assert(g_gc_log[0] == 33 && g_gc_log[1] == 22 && g_gc_log[2] == 11);

    /* 5. Hostile infinite-loop __gc during lua_close terminates cleanly via fuel bound (never hangs) */
    luagee_Limits lim;
    luagee_default_limits(&lim);
    lim.fuel_per_call = 5000;
    lim.fuel_per_tick = 10000;
    luagee_Keys keys = {1, 2, 3};
    lua_State *LH = luagee_newstate_with_limits(&lim, &keys);
    assert(LH != NULL);
    luaL_openlibs(LH);
    assert(luaL_dostring(LH,
        "trap = newproxy(true)\n"
        "getmetatable(trap).__gc = function() while true do end end\n"
    ) == LUA_OK);
    lua_close(LH);
}

static const char *call_pushvfstring_helper(lua_State *L, const char *fmt, ...) {
    va_list ap;
    const char *res;
    va_start(ap, fmt);
    res = lua_pushvfstring(L, fmt, ap);
    va_end(ap);
    return res;
}

static int c_throw_long_lerror(lua_State *L) {
    char big[10000];
    memset(big, 'b', sizeof(big) - 1);
    big[sizeof(big) - 1] = '\0';
    return luaL_error(L, "long:%f:%s", 42.0, big);
}

static void test_varargs_formatting_abi(void) {
    lua_State *L = luaL_newstate();
    assert(L != NULL);

    /* Lua 5.1 %f formatting (42 not 42.000000), %d, %c, %%, %s(NULL), %p */
    assert(strcmp(lua_pushfstring(L, "%f", 42.0), "42") == 0);
    assert(strcmp(lua_pushfstring(L, "%f", 0.1), "0.1") == 0);
    assert(strcmp(lua_pushfstring(L, "a%cz", 0), "az") == 0);
    assert(lua_objlen(L, -1) == 2);
    assert(strcmp(lua_pushfstring(L, "%d <%c> 100%% [%s]", -7, 'A', (const char *)NULL),
                  "-7 <A> 100% [(null)]") == 0);
    {
        int marker = 0;
        const char *ps = lua_pushfstring(L, "%p|%p", (void *)NULL, (void *)&marker);
        assert(strncmp(ps, "(nil)|0x", 8) == 0);
    }

    /* Security: %n must NEVER write memory, unsupported specifiers emit literally */
    {
        int written = 0;
        const char *s = lua_pushfstring(L, "hello%n world %x %5.2f trailing%", &written);
        assert(written == 0);
        assert(strcmp(s, "hello%n world %x %5.2f trailing%") == 0);
    }

    /* Direct lua_pushvfstring call */
    assert(strcmp(call_pushvfstring_helper(L, "vf:%s=%f", "pi", 3.5), "vf:pi=3.5") == 0);

    /* No 4 KiB truncation on lua_pushfstring or luaL_error */
    {
        char big[10000];
        memset(big, 'a', sizeof(big) - 1);
        big[sizeof(big) - 1] = '\0';
        size_t len = 0;
        lua_pushfstring(L, "%s", big);
        const char *out = lua_tolstring(L, -1, &len);
        assert(len == 9999);
        assert(out[0] == 'a' && out[9998] == 'a' && out[9999] == '\0');
    }
    lua_settop(L, 0);

    lua_pushcfunction(L, c_throw_long_lerror);
    assert(lua_pcall(L, 0, 0, 0) == LUA_ERRRUN);
    {
        size_t len = 0;
        const char *err = lua_tolstring(L, -1, &len);
        assert(len >= 9999 + 8);
        assert(strstr(err, "long:42:bbbb") != NULL);
    }
    lua_close(L);
}

static int c_close_in_cpcall(lua_State *L) {
    lua_close(L);
    lua_pushinteger(L, 42);
    return 0;
}

static const char *c_close_in_reader(lua_State *L, void *ud, size_t *sz) {
    int *done = (int *)ud;
    if (*done) {
        *sz = 0;
        return NULL;
    }
    *done = 1;
    lua_close(L);
    *sz = 8;
    return "return 1";
}

static int c_noop_fn(lua_State *L) {
    (void)L;
    return 0;
}

static int c_cpcall_rec(lua_State *L) {
    int *depth = (int *)lua_touserdata(L, 1);
    (*depth)++;
    if (*depth < 10000) {
        int st = lua_cpcall(L, c_cpcall_rec, depth);
        if (st != LUA_OK) {
            return lua_error(L);
        }
    }
    return 0;
}

static int c_yield_in_cpcall_inner(lua_State *L) {
    lua_pushstring(L, "payload");
    return lua_yield(L, 1);
}

static int c_run_cpcall_yield(lua_State *L) {
    int st = lua_cpcall(L, c_yield_in_cpcall_inner, NULL);
    lua_pushinteger(L, st);
    return lua_gettop(L);
}

static int c_checkstring_settop(lua_State *L) {
    const char *s = luaL_checkstring(L, 1);
    lua_settop(L, 0);
    lua_pushinteger(L, (lua_Integer)strlen(s));
    return 1;
}

static int c_co_prune_body(lua_State *L) {
    int i;
    for (i = 0; i < 300; i++) {
        (void)lua_newthread(L);
        lua_pop(L, 1);
    }
    lua_gc(L, LUA_GCCOLLECT, 0);
    for (i = 0; i < 300; i++) {
        (void)lua_newthread(L);
        lua_pop(L, 1);
    }
    lua_pushstring(L, "co ok");
    return 1;
}

static int c_openlib_huge_nup(lua_State *L) {
    static const luaL_Reg regs[] = {
        { "pwned_global", c_noop_fn },
        { NULL, NULL }
    };
    lua_newtable(L);
    luaL_openlib(L, NULL, regs, 10000);
    return 0;
}

static int c_err_boom(lua_State *L) {
    lua_pushstring(L, "boom");
    return lua_error(L);
}

static void test_phase2_capi_regressions(void) {
    lua_State *L = luaL_newstate();
    assert(L != NULL);
    luaL_openlibs(L);

    /* P0-3: reentrant lua_close inside lua_cpcall and lua_load reader must not UAF */
    assert(lua_cpcall(L, c_close_in_cpcall, NULL) == LUA_OK);
    {
        int done = 0;
        assert(lua_load(L, c_close_in_reader, &done, "=r") == LUA_OK);
        assert(lua_pcall(L, 0, 1, 0) == LUA_OK);
        assert(lua_tointeger(L, -1) == 1);
        lua_settop(L, 0);
    }

    /* P0-5: bounded nresults and native C-call depth + P1-12 yield in cpcall */
    lua_pushcfunction(L, c_noop_fn);
    assert(lua_pcall(L, 0, 500000, 0) == LUA_ERRMEM);
    assert(lua_gettop(L) == 1);
    lua_settop(L, 0);

    {
        int depth = 0;
        assert(lua_cpcall(L, c_cpcall_rec, &depth) == LUA_ERRRUN);
        assert(depth <= 200);
        assert(strstr(lua_tostring(L, -1), "C stack overflow") != NULL);
        lua_settop(L, 0);
    }

    lua_register(L, "run_cpcall_yield", c_run_cpcall_yield);
    assert(luaL_dostring(L,
        "local co = coroutine.create(function() return run_cpcall_yield() end)\n"
        "local ok, err, st = coroutine.resume(co)\n"
        "assert(ok == true and st == 2)\n"
        "assert(tostring(err):find('attempt to yield across metamethod/C-call boundary', 1, true))\n"
        "assert(coroutine.status(co) == 'dead')\n"
    ) == LUA_OK);

    /* P0-6 + ASan: tolstring lifetime across pop/settop/remove, findtable copy, active thread prune */
    assert(luaL_dostring(L, "cfg = { name = string.rep('x', 40) .. 'END' }") == LUA_OK);
    lua_getglobal(L, "cfg");
    lua_getfield(L, -1, "name");
    {
        const char *s = lua_tostring(L, -1);
        lua_pop(L, 2);
        assert(strlen(s) == 43);
        assert(strcmp(s + 40, "END") == 0);
    }

    lua_register(L, "checkstring_settop", c_checkstring_settop);
    assert(luaL_dostring(L,
        "local s = string.rep('y', 64); assert(checkstring_settop(s) == 64)"
    ) == LUA_OK);

    lua_pushstring(L, "below");
    lua_pushstring(L, "keepme-0123456789");
    {
        const char *keep = lua_tostring(L, -1);
        lua_remove(L, 1);
        lua_insert(L, 1);
        lua_settop(L, 1000);
        lua_settop(L, 1);
        assert(strcmp(keep, "keepme-0123456789") == 0);
        lua_settop(L, 0);
    }

    lua_pushstring(L, "csmoke.nested.mod");
    assert(luaL_findtable(L, LUA_GLOBALSINDEX, lua_tostring(L, -1), 0) == NULL);
    lua_settop(L, 0);

    {
        lua_State *co = lua_newthread(L);
        lua_pop(L, 1);
        lua_pushcfunction(co, c_co_prune_body);
        assert(lua_resume(co, 0) == LUA_OK);
        assert(strcmp(lua_tostring(co, -1), "co ok") == 0);
    }

    /* P1-12: openlib nup cap, abs_index bounds, registry._LOADED == package.loaded, pcall nil errfunc */
    assert(lua_cpcall(L, c_openlib_huge_nup, NULL) == LUA_ERRRUN);
    assert(strstr(lua_tostring(L, -1), "too many upvalues") != NULL);
    lua_getglobal(L, "pwned_global");
    assert(lua_isnil(L, -1));
    lua_settop(L, 0);

    lua_newtable(L);
    lua_pushstring(L, "secret_val");
    assert(luaL_ref(L, -5) == LUA_NOREF);
    lua_rawgeti(L, 1, 1);
    assert(lua_isnil(L, -1));
    lua_settop(L, 0);

    {
        static const luaL_Reg myregs[] = { { "ping", c_noop_fn }, { NULL, NULL } };
        luaL_register(L, "csmoke_mod", myregs);
        lua_pop(L, 1);
        assert(luaL_dostring(L,
            "local m = require('csmoke_mod')\n"
            "assert(m == csmoke_mod and package.loaded.csmoke_mod == csmoke_mod)\n"
        ) == LUA_OK);
        lua_getfield(L, LUA_REGISTRYINDEX, "_LOADED");
        lua_getglobal(L, "package");
        lua_getfield(L, -1, "loaded");
        assert(lua_rawequal(L, -1, -3) == 1);
        lua_settop(L, 0);
    }

    lua_pushnil(L);
    lua_pushcfunction(L, c_err_boom);
    assert(lua_pcall(L, 0, 0, 1) == LUA_ERRERR);
    assert(strcmp(lua_tostring(L, -1), "error in error handling") == 0);
    lua_settop(L, 0);

    lua_pushnumber(L, 3.0);
    lua_pushcfunction(L, c_err_boom);
    assert(lua_pcall(L, 0, 0, 1) == LUA_ERRERR);
    assert(strcmp(lua_tostring(L, -1), "error in error handling") == 0);
    lua_settop(L, 0);

    /* P2: pushcclosure(NULL, 2) stack balance + luagee_Limits.struct_size ABI check */
    lua_pushinteger(L, 11);
    lua_pushinteger(L, 22);
    lua_pushcclosure(L, NULL, 2);
    assert(lua_gettop(L) == 1);
    assert(lua_isnil(L, -1));
    lua_settop(L, 0);

    {
        luagee_Limits bad;
        memset(&bad, 0, sizeof(bad));
        assert(luagee_get_limits(L, &bad) != 0);
        assert(luagee_set_limits(L, &bad) != 0);
        assert(luagee_newstate_with_limits(&bad, NULL) == NULL);

        luagee_default_limits(&bad);
        assert(bad.struct_size == (uint32_t)sizeof(luagee_Limits));
        assert(luagee_get_limits(L, &bad) == 0);
        assert(luagee_set_limits(L, &bad) == 0);

        bad.struct_size -= 4u;
        assert(luagee_get_limits(L, &bad) != 0);
        assert(luagee_set_limits(L, &bad) != 0);
        assert(luagee_newstate_with_limits(&bad, NULL) == NULL);
    }

    /* Header masks & lua_Hook typedef compile check */
    {
        int masks = LUA_MASKCALL | LUA_MASKRET | LUA_MASKLINE | LUA_MASKCOUNT;
        lua_Hook hook = NULL;
        assert(masks == 15);
        assert(hook == NULL);
    }

    lua_close(L);
}

int main(void) {
    test_core_c_integration();
    test_limits_and_determinism();
    test_userdata_gc_and_lua_close();
    test_varargs_formatting_abi();
    test_phase2_capi_regressions();
    printf("c_smoke: ALL TESTS PASSED\n");
    return 0;
}
