// Minimal CLI runner for moo (deterministic fixed-point Luau fork).
// Usage: moo_runner [--sandbox] <script.lua>

#include "Luau/Compiler.h"
#include "lua.h"
#include "lualib.h"

#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <sstream>
#include <string>

static std::string g_base_dir = ".";

static bool read_file(const std::string& path, std::string& out) {
    std::ifstream in(path, std::ios::in | std::ios::binary);
    if (!in)
        return false;
    std::ostringstream ss;
    ss << in.rdbuf();
    out = ss.str();
    return true;
}

static std::string parent_dir(const std::string& path) {
    size_t pos = path.find_last_of('/');
    if (pos == std::string::npos)
        return ".";
    if (pos == 0)
        return "/";
    return path.substr(0, pos);
}

static bool compile_and_load(lua_State* L, const std::string& src, const std::string& chunk_name) {
    Luau::CompileOptions opts;
    opts.optimizationLevel = 2;
    std::string bytecode = Luau::compile(src, opts);
    if (luau_load(L, chunk_name.c_str(), bytecode.data(), bytecode.size(), 0) != 0)
        return false;
    return true;
}

static int lua_require(lua_State* L) {
    const char* name = luaL_checkstring(L, 1);
    luaL_findtable(L, LUA_REGISTRYINDEX, "_LOADED", 8);
    lua_getfield(L, -1, name);
    if (!lua_isnil(L, -1))
        return 1;
    lua_pop(L, 1);

    std::string rel(name);
    for (char& c : rel) {
        if (c == '.')
            c = '/';
    }
    std::string path = g_base_dir + "/" + rel + ".lua";
    std::string src;
    if (!read_file(path, src)) {
        luaL_error(L, "module '%s' not found", name);
        return 0;
    }

    std::string chunk = "@" + rel + ".lua";
    if (!compile_and_load(L, src, chunk)) {
        lua_error(L);
        return 0;
    }
    lua_call(L, 0, 1);
    if (lua_isnil(L, -1)) {
        lua_pop(L, 1);
        lua_pushboolean(L, 1);
    }
    lua_pushvalue(L, -1);
    lua_setfield(L, -3, name);
    return 1;
}

int main(int argc, char** argv) {
    bool sandbox = false;
    const char* script_path = nullptr;
    for (int i = 1; i < argc; ++i) {
        if (std::strcmp(argv[i], "--sandbox") == 0) {
            sandbox = true;
        } else if (!script_path) {
            script_path = argv[i];
        } else {
            std::fprintf(stderr, "usage: moo_runner [--sandbox] <script.lua>\n");
            return 2;
        }
    }
    if (!script_path) {
        std::fprintf(stderr, "usage: moo_runner [--sandbox] <script.lua>\n");
        return 2;
    }

    std::string path(script_path);
    g_base_dir = parent_dir(path);
    std::string src;
    if (!read_file(path, src)) {
        std::fprintf(stderr, "moo_runner: cannot read %s\n", script_path);
        return 1;
    }

    lua_State* L = luaL_newstate();
    if (!L) {
        std::fprintf(stderr, "moo_runner: failed to create state\n");
        return 1;
    }
    luaL_openlibs(L);
    lua_pushcfunction(L, lua_require, "require");
    lua_setglobal(L, "require");

    if (sandbox) {
        luaL_sandbox(L);
        luaL_sandboxthread(L);
    }

    std::string chunk = "@" + path;
    if (!compile_and_load(L, src, chunk)) {
        std::fprintf(stderr, "moo: %s\n", lua_tostring(L, -1));
        lua_close(L);
        return 1;
    }
    if (lua_pcall(L, 0, 0, 0) != LUA_OK) {
        const char* msg = lua_tostring(L, -1);
        std::fprintf(stderr, "moo: %s\n", msg ? msg : "(non-string error)");
        lua_close(L);
        return 1;
    }
    lua_close(L);
    return 0;
}
