// Minimal CLI runner for Zenroom (Lua 5.4, LUA_32BITS=1).
// Usage: zenroom_runner [--capped] <script.lua>

#include "zenroom.h"
#include "lua.h"
#include "lauxlib.h"
#include "lualib.h"

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static char* read_file(const char* path, size_t* out_len) {
    FILE* f = fopen(path, "rb");
    if (!f)
        return NULL;
    if (fseek(f, 0, SEEK_END) != 0) {
        fclose(f);
        return NULL;
    }
    long sz = ftell(f);
    if (sz < 0) {
        fclose(f);
        return NULL;
    }
    rewind(f);
    char* buf = (char*)malloc((size_t)sz + 1);
    if (!buf) {
        fclose(f);
        return NULL;
    }
    size_t n = fread(buf, 1, (size_t)sz, f);
    fclose(f);
    buf[n] = '\0';
    if (out_len)
        *out_len = n;
    return buf;
}

typedef struct {
    uint64_t remaining;
} FuelHook;

static FuelHook g_fuel = { 1ULL << 40 };

static void count_hook(lua_State* L, lua_Debug* ar) {
    (void)ar;
    if (g_fuel.remaining <= 10000) {
        g_fuel.remaining = 0;
        luaL_error(L, "instruction limit exceeded");
    }
    g_fuel.remaining -= 10000;
}

typedef struct {
    lua_Alloc orig_alloc;
    size_t used;
    size_t limit;
} CapAlloc;

static CapAlloc g_cap = { NULL, 0, 0 };

static void* capped_alloc(void* ud, void* ptr, size_t osize, size_t nsize) {
    size_t old_bytes = ptr ? osize : 0;
    if (nsize > old_bytes && g_cap.used + (nsize - old_bytes) > g_cap.limit)
        return NULL;
    void* res = g_cap.orig_alloc(ud, ptr, osize, nsize);
    if (res || nsize == 0) {
        g_cap.used = g_cap.used - old_bytes + nsize;
    }
    return res;
}

static char* g_base_dir = NULL;

static int lua_dir_require(lua_State* L) {
    const char* name = luaL_checkstring(L, 1);
    luaL_getsubtable(L, LUA_REGISTRYINDEX, "_LOADED");
    lua_getfield(L, -1, name);
    if (!lua_isnil(L, -1))
        return 1;
    lua_pop(L, 1);

    size_t nlen = strlen(name);
    size_t dlen = strlen(g_base_dir);
    char* path = (char*)malloc(dlen + 1 + nlen + 5);
    if (!path)
        return luaL_error(L, "out of memory");
    memcpy(path, g_base_dir, dlen);
    path[dlen] = '/';
    for (size_t i = 0; i < nlen; ++i) {
        path[dlen + 1 + i] = (name[i] == '.') ? '/' : name[i];
    }
    memcpy(path + dlen + 1 + nlen, ".lua", 5);

    size_t len = 0;
    char* src = read_file(path, &len);
    if (!src) {
        free(path);
        return luaL_error(L, "module '%s' not found", name);
    }
    int status = luaL_loadbuffer(L, src, len, path);
    free(src);
    free(path);
    if (status != LUA_OK)
        return lua_error(L);
    lua_call(L, 0, 1);
    if (lua_isnil(L, -1)) {
        lua_pop(L, 1);
        lua_pushboolean(L, 1);
    }
    lua_pushvalue(L, -1);
    lua_setfield(L, -3, name);
    return 1;
}

static void add_package_path(lua_State* L, const char* script_path) {
    const char* slash = strrchr(script_path, '/');
    size_t dir_len = slash ? (size_t)(slash - script_path) : 1;
    g_base_dir = (char*)malloc(dir_len + 1);
    if (!g_base_dir)
        return;
    if (slash) {
        memcpy(g_base_dir, script_path, dir_len);
        g_base_dir[dir_len] = '\0';
    } else {
        g_base_dir[0] = '.';
        g_base_dir[1] = '\0';
    }
    lua_pushcfunction(L, lua_dir_require);
    lua_setglobal(L, "require");
}

int main(int argc, char** argv) {
    int capped = 0;
    const char* script_path = NULL;
    for (int i = 1; i < argc; ++i) {
        if (strcmp(argv[i], "--capped") == 0) {
            capped = 1;
        } else if (!script_path) {
            script_path = argv[i];
        } else {
            fprintf(stderr, "usage: zenroom_runner [--capped] <script.lua>\n");
            return 2;
        }
    }
    if (!script_path) {
        fprintf(stderr, "usage: zenroom_runner [--capped] <script.lua>\n");
        return 2;
    }

    size_t len = 0;
    char* src = read_file(script_path, &len);
    if (!src) {
        fprintf(stderr, "zenroom_runner: cannot read %s\n", script_path);
        return 1;
    }

    zenroom_t* Z = zen_init("debug=0", NULL, NULL);
    if (!Z || !Z->lua) {
        fprintf(stderr, "zenroom_runner: zen_init failed\n");
        free(src);
        return 1;
    }
    lua_State* L = (lua_State*)Z->lua;
    add_package_path(L, script_path);

    void* orig_ud = NULL;
    if (capped) {
        g_cap.orig_alloc = lua_getallocf(L, &orig_ud);
        g_cap.used = 0;
        g_cap.limit = 512ULL << 20;
        lua_setallocf(L, capped_alloc, orig_ud);
        g_fuel.remaining = 1ULL << 40;
        lua_sethook(L, count_hook, LUA_MASKCOUNT, 10000);
    }

    int rc = 0;
    if (luaL_loadbuffer(L, src, len, script_path) != LUA_OK) {
        const char* msg = lua_tostring(L, -1);
        fprintf(stderr, "zenroom: %s\n", msg ? msg : "(load error)");
        rc = 1;
    } else if (lua_pcall(L, 0, 0, 0) != LUA_OK) {
        const char* msg = lua_tostring(L, -1);
        fprintf(stderr, "zenroom: %s\n", msg ? msg : "(runtime error)");
        rc = 1;
    }

    if (capped) {
        lua_setallocf(L, g_cap.orig_alloc, orig_ud);
    }
    zen_teardown(Z);
    free(src);
    return rc;
}
