/* Exercise mpv's built-in Lua modules through the Lua 5.1 C API. */
#include "capi_common.h"
#include <unistd.h>

#define OPTIONS_PROPERTY "options/script-opts"

typedef struct {
    capi_transcript transcript;
    int observer;
} MpvHost;

static MpvHost *host(lua_State *L) {
    MpvHost *context = lua_touserdata(L, lua_upvalueindex(1));
    CAPI_CHECK(context != NULL);
    return context;
}

static int message(lua_State *L, const char *level) {
    size_t length;
    const char *line = luaL_checklstring(L, 1, &length);
    CAPI_CHECK(length < 4000 && strlen(line) == length);
    capi_transcript_logf(&host(L)->transcript, "%s %s", level, line);
    return 0;
}

static int debug_message(lua_State *L) { return message(L, "debug"); }
static int error_message(lua_State *L) { return message(L, "error"); }
static int info_message(lua_State *L) { return message(L, "info"); }
static int warn_message(lua_State *L) { return message(L, "warn"); }

static int get_script_name(lua_State *L) {
    lua_pushliteral(L, "wave2");
    return 1;
}

static int find_config_file(lua_State *L) {
    CAPI_CHECK(strcmp(luaL_checkstring(L, 1), "script-opts/wave2.conf") == 0);
    lua_pushnil(L);
    return 1;
}

static int get_property_native(lua_State *L) {
    CAPI_CHECK(strcmp(luaL_checkstring(L, 1), OPTIONS_PROPERTY) == 0);
    lua_getglobal(L, "mpv_initial_options");
    luaL_checktype(L, -1, LUA_TTABLE);
    return 1;
}

static int observe_property(lua_State *L) {
    MpvHost *context = host(L);
    CAPI_CHECK(strcmp(luaL_checkstring(L, 1), OPTIONS_PROPERTY) == 0);
    CAPI_CHECK(strcmp(luaL_checkstring(L, 2), "native") == 0);
    luaL_checktype(L, 3, LUA_TFUNCTION);
    CAPI_CHECK(context->observer == LUA_NOREF);
    lua_pushvalue(L, 3);
    context->observer = luaL_ref(L, LUA_REGISTRYINDEX);
    return 0;
}

static void checked_call(lua_State *L, int status) {
    if (status != LUA_OK) {
        const char *error = lua_tostring(L, -1);
        fprintf(stderr, "mpv fixture: %s\n", error ? error : "non-string Lua error");
    }
    CAPI_CHECK(status == LUA_OK);
}

/* Consume the table or loader on the stack and register it on package. */
static void register_module(lua_State *L, const char *section, const char *module) {
    lua_getglobal(L, "package");
    lua_getfield(L, -1, section);
    lua_pushvalue(L, -3);
    lua_setfield(L, -2, module);
    lua_pop(L, 3);
}

static void publish_updates(lua_State *L, const MpvHost *context, capi_run_mode mode) {
    CAPI_CHECK(context->observer > 0);
    lua_getglobal(L, "mpv_updates");
    int updates = lua_gettop(L);
    CAPI_CHECK(lua_istable(L, updates));
    size_t count = lua_objlen(L, updates);
    CAPI_CHECK(count == 4);
    for (size_t index = 1; index <= count; ++index) {
        if (mode == CAPI_MODE_GC_STRESS) {
            /* The native observer must stay alive through collection. */
            lua_gc(L, LUA_GCCOLLECT, 0);
        }
        lua_rawgeti(L, LUA_REGISTRYINDEX, context->observer);
        CAPI_CHECK(lua_isfunction(L, -1));
        lua_pushliteral(L, OPTIONS_PROPERTY);
        lua_rawgeti(L, updates, (int)index);
        CAPI_CHECK(lua_istable(L, -1));
        checked_call(L, lua_pcall(L, 2, 0, 0));
    }
    lua_pop(L, 1);
    luaL_unref(L, LUA_REGISTRYINDEX, context->observer);
    checked_call(L, luaL_dostring(L, "mpv_verify_updates()"));
}

static void run_suite(capi_run_mode mode, const char *label) {
    static const luaL_Reg api[] = {
        {"get_script_name", get_script_name}, {"find_config_file", find_config_file},
        {"get_property_native", get_property_native}, {"observe_property", observe_property},
        {NULL, NULL}
    };
    static const luaL_Reg messages[] = {
        {"debug", debug_message}, {"error", error_message},
        {"info", info_message}, {"warn", warn_message}, {NULL, NULL}
    };
    static const struct { const char *name, *file; } modules[] = {
        {"mp.assdraw", "assdraw.lua"}, {"mp.options", "options.lua"}
    };
    lua_State *L = capi_create_state(mode, 0, 1000000, 1000000, 16u << 20, 1);
    MpvHost context = {.observer = LUA_NOREF};
    capi_transcript_init(&context.transcript, 0);
    lua_pushlightuserdata(L, &context);
    luaL_openlib(L, "mp", api, 1);
    lua_pop(L, 1);
    lua_newtable(L);
    lua_pushlightuserdata(L, &context);
    luaL_openlib(L, NULL, messages, 1);
    register_module(L, "loaded", "mp.msg");

    for (size_t index = 0; index < sizeof(modules) / sizeof(modules[0]); ++index) {
        char path[32];
        capi_join_path(path, sizeof(path), ".", modules[index].file);
        checked_call(L, luaL_loadfile(L, path));
        register_module(L, "preload", modules[index].name);
    }
    capi_load_and_run_file(L, "./run.lua");
    publish_updates(L, &context, mode);
    CAPI_CHECK(lua_gettop(L) == 0);
    CAPI_CHECK(context.transcript.events == 9);
    char digest[65];
    capi_transcript_finish(&context.transcript, digest);
    printf("%s: engine=%s events=%llu sha256=%s fuel=%llu memory=%zu\n",
           label, capi_engine_name(), (unsigned long long)context.transcript.events,
           digest, (unsigned long long)capi_fuel_used(L), capi_memory_used(L));
    lua_close(L);
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s <mpv-suite-dir>\n", argv[0]);
        return 2;
    }
    /* Chunk names are accounted in the VM, so use relative filenames. */
    if (chdir(argv[1]) != 0) {
        perror(argv[1]);
        return 2;
    }
    capi_sha256_selftest();
#ifdef HARNESS_LUAGEE
    run_suite(CAPI_MODE_SEED_A, "seed-A");
    run_suite(CAPI_MODE_SEED_B, "seed-B");
    run_suite(CAPI_MODE_GC_STRESS, "gc-stress");
#else
    run_suite(CAPI_MODE_SEED_A, capi_engine_name());
#endif
    return 0;
}
