/*
 * lualib.h — Lua 5.1 standard library openers for luagee_capi (sandboxed; no io/os).
 */

#ifndef lualib_h
#define lualib_h

#include "lua.h"

#ifdef __cplusplus
extern "C" {
#endif

#define LUA_COLIBNAME   "coroutine"
#define LUA_TABLIBNAME  "table"
#define LUA_STRLIBNAME  "string"
#define LUA_MATHLIBNAME "math"
#define LUA_DBLIBNAME   "debug"
#define LUA_LOADLIBNAME "package"
#define LUA_BITLIBNAME  "bit"
#define LUA_UTF8LIBNAME "utf8"

LUALIB_API int  luaopen_base(lua_State *L);
LUALIB_API int  luaopen_table(lua_State *L);
LUALIB_API int  luaopen_string(lua_State *L);
LUALIB_API int  luaopen_math(lua_State *L);
LUALIB_API int  luaopen_debug(lua_State *L);
LUALIB_API int  luaopen_package(lua_State *L);
LUALIB_API int  luaopen_bit(lua_State *L);
LUALIB_API int  luaopen_utf8(lua_State *L);

/* Open all sandboxed standard libraries */
LUALIB_API void luaL_openlibs(lua_State *L);

#ifdef __cplusplus
}
#endif

#endif /* lualib_h */
