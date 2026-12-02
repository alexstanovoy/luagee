/*
 * recoil_capi_harness.c — Deterministic C11 RecoilEngine (SpringRTS) LuaGadgets & Utilities host
 * over Lua 5.1 C-API.
 *
 * Runs 5 unmodified upstream RecoilEngine Lua modules (GPL-2.0, fetched into temp/suites/recoil/):
 *   - cont/base/springcontent/LuaHandler/Utilities/vector.lua
 *       (real production stress test of newproxy(true)/newproxy(proto) + weak-key ephemeron
 *        table (__mode="k") + Lua __gc finalizer recycling vector storage tables!)
 *   - cont/base/springcontent/LuaHandler/Utilities/table.lua
 *   - cont/base/springcontent/LuaHandler/Utilities/list.lua
 *   - cont/base/springcontent/LuaGadgets/actions.lua
 *   - cont/base/springcontent/LuaGadgets/callins.lua
 *
 * Exercises: newproxy + __mode="k" + Lua __gc recycling across GC cycles, C userdata __gc
 * (Spring.Unit), luaL_loadfile, luaL_register, lua_pcall, lua_gc, lua_close, luagee_set_keys,
 * luagee_fuel_used.
 */

#include "capi_common.h"

#define MT_UNIT "Spring.Unit"

typedef struct RecoilHost {
    capi_transcript *tr;
    uint64_t udata_created;
    uint64_t udata_finalized;
    int gc_stress;
} RecoilHost;

typedef struct UnitUd {
    int id;
    int team;
    double hp;
} UnitUd;

static int g_recoil_key = 0;

static RecoilHost *get_host(lua_State *L) {
    lua_pushlightuserdata(L, &g_recoil_key);
    lua_rawget(L, LUA_REGISTRYINDEX);
    RecoilHost *h = (RecoilHost *)lua_touserdata(L, -1);
    lua_pop(L, 1);
    CAPI_CHECK(h != NULL);
    return h;
}

static int spring_echo(lua_State *L) {
    RecoilHost *h = get_host(L);
    const char *msg = luaL_checkstring(L, 1);
    capi_transcript_logf(h->tr, "Spring.Echo: %s", msg);
    return 0;
}

static int script_get_name(lua_State *L) {
    lua_pushliteral(L, "LuaRules");
    return 1;
}

static int send_to_unsynced(lua_State *L) {
    RecoilHost *h = get_host(L);
    int n = lua_gettop(L);
    for (int i = 1; i <= n; ++i) {
        if (lua_isstring(L, i)) {
            capi_transcript_logf(h->tr, "SendToUnsynced[%d]=%s", i, lua_tostring(L, i));
        } else if (lua_isnumber(L, i)) {
            capi_transcript_logf(h->tr, "SendToUnsynced[%d]=%.14g", i, lua_tonumber(L, i));
        }
    }
    return 0;
}

static int unit_new(lua_State *L) {
    RecoilHost *h = get_host(L);
    UnitUd *u = (UnitUd *)lua_newuserdata(L, sizeof(UnitUd));
    u->id = (int)luaL_checkinteger(L, 1);
    u->team = (int)luaL_checkinteger(L, 2);
    u->hp = luaL_checknumber(L, 3);
    luaL_getmetatable(L, MT_UNIT);
    lua_setmetatable(L, -2);
    h->udata_created += 1;
    return 1;
}

static int unit_index(lua_State *L) {
    UnitUd *u = (UnitUd *)luaL_checkudata(L, 1, MT_UNIT);
    const char *k = luaL_checkstring(L, 2);
    if (strcmp(k, "id") == 0) { lua_pushinteger(L, u->id); return 1; }
    if (strcmp(k, "team") == 0) { lua_pushinteger(L, u->team); return 1; }
    if (strcmp(k, "hp") == 0) { lua_pushnumber(L, u->hp); return 1; }
    lua_pushnil(L);
    return 1;
}

static int unit_gc(lua_State *L) {
    RecoilHost *h = get_host(L);
    h->udata_finalized += 1;
    return 0;
}

static int host_log(lua_State *L) {
    RecoilHost *h = get_host(L);
    const char *s = luaL_checkstring(L, 1);
    capi_transcript_logf(h->tr, "%s", s);
    return 0;
}

typedef struct RecoilStats {
    char sha[65];
    uint64_t udata_gc;
    uint64_t events;
    uint64_t fuel;
} RecoilStats;

static RecoilStats run_recoil_suite(const char *suite_dir, capi_run_mode mode, const char *label) {
    capi_transcript tr;
    capi_transcript_init(&tr, 0);

    RecoilHost h;
    memset(&h, 0, sizeof(h));
    h.tr = &tr;
    h.gc_stress = (mode == CAPI_MODE_GC_STRESS);

    lua_State *L = capi_create_state(mode, 0x5245434f494cULL, 1ULL << 30, 1ULL << 32, 32u * 1024u * 1024u, 1);

    lua_pushlightuserdata(L, &g_recoil_key);
    lua_pushlightuserdata(L, &h);
    lua_rawset(L, LUA_REGISTRYINDEX);

    luaL_newmetatable(L, MT_UNIT);
    lua_pushcfunction(L, unit_index); lua_setfield(L, -2, "__index");
    lua_pushcfunction(L, unit_gc);    lua_setfield(L, -2, "__gc");
    lua_pop(L, 1);

    static const luaL_Reg spring_lib[] = {
        {"Echo", spring_echo},
        {"CreateUnitProxy", unit_new},
        {NULL, NULL}
    };
    luaL_register(L, "Spring", spring_lib); lua_pop(L, 1);

    static const luaL_Reg script_lib[] = {
        {"GetName", script_get_name},
        {NULL, NULL}
    };
    luaL_register(L, "Script", script_lib); lua_pop(L, 1);

    lua_pushcfunction(L, send_to_unsynced); lua_setglobal(L, "SendToUnsynced");
    lua_pushcfunction(L, host_log);         lua_setglobal(L, "__log");

    /* Load first 4 unmodified upstream RecoilEngine Lua files into global scope */
    static const char *files[] = {
        "cont/base/springcontent/LuaHandler/Utilities/table.lua",
        "cont/base/springcontent/LuaHandler/Utilities/vector.lua",
        "cont/base/springcontent/LuaHandler/Utilities/list.lua",
        "cont/base/springcontent/LuaGadgets/actions.lua",
    };
    for (size_t i = 0; i < sizeof(files) / sizeof(files[0]); ++i) {
        char path[1024];
        capi_join_path(path, sizeof(path), suite_dir, files[i]);
        capi_load_and_run_file(L, path);
    }

    /* Load LuaGadgets/callins.lua into an isolated gadget environment via C-API lua_setfenv / lua_getfenv,
     * mirroring SpringRTS/Recoil's per-gadget environment sandboxing, and expose its tables to the driver. */
    {
        char path[1024];
        capi_join_path(path, sizeof(path), suite_dir, "cont/base/springcontent/LuaGadgets/callins.lua");
        CAPI_CHECK(luaL_loadfile(L, path) == LUA_OK);
        lua_newtable(L);                                 /* env */
        lua_getglobal(L, "ipairs"); lua_setfield(L, -2, "ipairs");
        lua_pushvalue(L, -1);                            /* duplicate env for verification */
        lua_insert(L, -3);                               /* stack: env_copy, chunk, env */
        CAPI_CHECK(lua_setfenv(L, -2) == 1);             /* stack: env_copy, chunk */
        lua_getfenv(L, -1);                              /* stack: env_copy, chunk, got_env */
        CAPI_CHECK(lua_rawequal(L, -1, -3) == 1);
        lua_pop(L, 1);                                   /* stack: env_copy, chunk */
        if (lua_pcall(L, 0, 0, 0) != LUA_OK) {
            fprintf(stderr, "FATAL: callins.lua in lua_setfenv failed: %s\n", lua_tostring(L, -1));
            exit(1);
        }
        /* Verify CALLIN_LIST stayed strictly isolated in env_copy and did not leak into _G */
        lua_getglobal(L, "CALLIN_LIST");
        CAPI_CHECK(lua_isnil(L, -1));
        lua_pop(L, 1);
        lua_getfield(L, -1, "CALLIN_LIST"); lua_setglobal(L, "CALLIN_LIST");
        lua_getfield(L, -1, "CALLIN_MAP");  lua_setglobal(L, "CALLIN_MAP");
        lua_pop(L, 1); /* pop env_copy */
    }

    /* Driver exercising all 5 loaded upstream RecoilEngine modules thoroughly */
    const char *driver =
        "-- 1. Utilities/vector.lua: newproxy + __mode='k' + __gc recycling stress!\n"
        "local orig_vec_gc = Vector.__gc\n"
        "local vec_gc_runs = 0\n"
        "function Vector:__gc()\n"
        "    vec_gc_runs = vec_gc_runs + 1\n"
        "    return orig_vec_gc(self)\n"
        "end\n"
        "local acc_x, acc_y = 0, 0\n"
        "for round = 1, 5 do\n"
        "    for i = 1, 100 do\n"
        "        local a = Vector:New(i, i * 2)\n"
        "        local b = Vector:New(3, -4)\n"
        "        local c = (a + b) - Vector:New(1, 1)\n"
        "        local d = (c * 2) / 2\n"
        "        assert(d == c)\n"
        "        assert(isvector(d))\n"
        "        assert(Vector:New(1, 2) < Vector:New(1, 3))\n"
        "        assert(Vector:New(1, 2) <= Vector:New(1, 2))\n"
        "        local p = d:perpendicular()\n"
        "        assert(d * p == 0)\n"
        "        local rot = Vector:New(1, 0):rotated(math.pi / 2)\n"
        "        assert(math.abs(rot.x) < 1e-12 and math.abs(rot.y - 1) < 1e-12)\n"
        "        local proj = Vector:New(3, 4):projectOn(Vector:New(1, 0))\n"
        "        assert(proj.x == 3 and proj.y == 0)\n"
        "        assert(Vector:New(2, 3):cross(Vector:New(4, 5)) == -2)\n"
        "        acc_x = acc_x + d.x\n"
        "        acc_y = acc_y + d.y\n"
        "    end\n"
        "    -- Force GC so dead Vector proxies trigger Vector:__gc() and recycle backing tables!\n"
        "    collectgarbage('collect')\n"
        "end\n"
        "assert(vec_gc_runs == 10000, 'expected 10000 Vector:__gc runs, got ' .. vec_gc_runs)\n"
        "local live_v = Vector:New(3, 4)\n"
        "assert(live_v:len() == 5 and live_v:len2() == 25)\n"
        "live_v:normalize_inplace()\n"
        "__log(string.format('vec gc=%d acc=(%.14g,%.14g) norm=(%.6f,%.6f)', vec_gc_runs, acc_x, acc_y, live_v.x, live_v.y))\n"
        "\n"
        "-- 2. Utilities/table.lua\n"
        "local merged = tmerge({ a = 1, sub = { x = 10 } }, { b = 2, sub = { x = 99, y = 20 } })\n"
        "assert(merged.a == 1 and merged.b == 2 and merged.sub.x == 10 and merged.sub.y == 20)\n"
        "local arr = { 'armcom', 'corcom' }\n"
        "tappend(arr, { 'armpw', 'corak' })\n"
        "assert(#arr == 4 and tfind(arr, 'armpw') and not tfind(arr, 'unknown'))\n"
        "tprinttable(arr, 2)\n"
        "\n"
        "-- 3. Utilities/list.lua\n"
        "local L = CreateList('GameFrame', function(a, b) return a.layer < b.layer end)\n"
        "local g1 = { _info = { name = 'econ', layer = 10 } }\n"
        "local g2 = { _info = { name = 'ai',   layer = -5 } }\n"
        "local g3 = { _info = { name = 'fx',   layer = 0  } }\n"
        "assert(L:Insert(g1, 'd1'))\n"
        "assert(L:Insert(g2, 'd2'))\n"
        "assert(L:Insert(g3, 'd3'))\n"
        "local fwd = {}\n"
        "for item, data in L:iter() do fwd[#fwd + 1] = item.owner._info.name .. ':' .. data end\n"
        "__log('list_fwd=' .. table.concat(fwd, ','))\n"
        "assert(L:Remove(g3))\n"
        "local rev = {}\n"
        "for item, data in L:rev_iter() do rev[#rev + 1] = item.owner._info.name .. ':' .. data end\n"
        "__log('list_rev=' .. table.concat(rev, ','))\n"
        "\n"
        "-- 4. LuaGadgets/actions.lua\n"
        "local gadA = { ghInfo = { name = 'gadA', layer = 1 } }\n"
        "local gadB = { ghInfo = { name = 'gadB', layer = 2 } }\n"
        "assert(actionHandler.AddChatAction(gadA, 'spawn', function(cmd, msg, words, pid)\n"
        "    __log('chat:' .. cmd .. ':' .. msg .. ':n=' .. #words .. ':p=' .. pid)\n"
        "    return true\n"
        "end, ' <unit> <count>'))\n"
        "assert(actionHandler.AddChatAction(gadB, 'cheat', function() return false end, ' toggle'))\n"
        "assert(actionHandler.AddSyncAction(gadA, 'sync_ev', function(a, b, c)\n"
        "    __log('sync:' .. a .. ':' .. tostring(b) .. ':' .. tostring(c))\n"
        "    return true\n"
        "end))\n"
        "assert(actionHandler.HaveChatAction() and actionHandler.HaveSyncAction())\n"
        "assert(actionHandler.GotChatMsg('spawn armcom 3', 7))\n"
        "assert(actionHandler.GotChatMsg('help', 7))\n"
        "assert(actionHandler.GotChatMsg('help spawn', 7))\n"
        "assert(actionHandler.RecvFromSynced('sync_ev', 42, 'ok'))\n"
        "actionHandler.RemoveGadgetActions(gadA)\n"
        "assert(not actionHandler.GotChatMsg('spawn armcom 1', 7))\n"
        "\n"
        "-- 5. LuaGadgets/callins.lua + Spring.Unit C userdata __gc\n"
        "assert(CALLIN_MAP['GameFrame'] ~= nil and CALLIN_MAP['UnitCreated'] ~= nil)\n"
        "__log('callins_count=' .. #CALLIN_LIST)\n"
        "local units = {}\n"
        "local hp_sum = 0\n"
        "for i = 1, 40 do\n"
        "    local u = Spring.CreateUnitProxy(1000 + i, i % 2, 100.0 + i)\n"
        "    units[i] = u\n"
        "    hp_sum = hp_sum + u.hp\n"
        "end\n"
        "__log(string.format('units=%d hp_sum=%.14g', #units, hp_sum))\n";

    if (luaL_dostring(L, driver) != LUA_OK) {
        fprintf(stderr, "FATAL: Recoil driver failed: %s\n", lua_tostring(L, -1));
        exit(1);
    }

    if (h.gc_stress) {
        lua_gc(L, LUA_GCCOLLECT, 0);
    }

    uint64_t fuel = capi_fuel_used(L);
#ifdef HARNESS_LUAGEE
    CAPI_CHECK(capi_memory_used(L) > 0);
#endif
    lua_close(L);

    CAPI_CHECK(h.udata_created == 40 && h.udata_finalized == 40);

    RecoilStats st;
    capi_transcript_finish(&tr, st.sha);
    st.udata_gc = h.udata_finalized;
    st.events = tr.events;
    st.fuel = fuel;

    printf("%s: engine=%s modules=5 events=%llu udata_gc=%llu fuel=%llu sha256=%s\n",
           label, capi_engine_name(),
           (unsigned long long)st.events,
           (unsigned long long)st.udata_gc,
           (unsigned long long)st.fuel,
           st.sha);
    return st;
}

int main(int argc, char **argv) {
    capi_sha256_selftest();
    if (argc < 2) {
        fprintf(stderr, "usage: %s <recoil-suite-dir>\n", argv[0]);
        return 2;
    }
    const char *suite_dir = argv[1];

#ifdef HARNESS_LUAGEE
    RecoilStats a  = run_recoil_suite(suite_dir, CAPI_MODE_SEED_A,    "seed-A");
    RecoilStats b  = run_recoil_suite(suite_dir, CAPI_MODE_SEED_B,    "seed-B");
    RecoilStats gc = run_recoil_suite(suite_dir, CAPI_MODE_GC_STRESS, "gc-stress");

    if (strcmp(a.sha, b.sha) != 0 || a.fuel != b.fuel || a.udata_gc != b.udata_gc) {
        fprintf(stderr, "FAIL: Recoil Seed A != Seed B\n");
        return 1;
    }
    if (strcmp(a.sha, gc.sha) != 0 || a.udata_gc != gc.udata_gc) {
        fprintf(stderr, "FAIL: Recoil Seed A != GC stress\n");
        return 1;
    }
#else
    (void)run_recoil_suite(suite_dir, CAPI_MODE_SEED_A, capi_engine_name());
#endif
    return 0;
}
