/*
 * luaconf.h — Lua 5.1 ABI configuration for luagee_capi.
 */

#ifndef luaconf_h
#define luaconf_h

#include <limits.h>
#include <stddef.h>
#include <stdio.h>

#if defined(_WIN32) && defined(LUA_BUILD_AS_DLL)
#  if defined(LUA_CORE) || defined(LUA_LIB)
#    define LUA_API __declspec(dllexport)
#  else
#    define LUA_API __declspec(dllimport)
#  endif
#else
#  define LUA_API extern
#endif

#define LUALIB_API LUA_API

#define LUA_NUMBER          double
#define LUA_NUMBER_SCAN     "%lf"
#define LUA_NUMBER_FMT      "%.14g"
#define LUA_INTEGER         ptrdiff_t

#define LUA_IDSIZE          60
#define LUAL_BUFFERSIZE     8192

#define LUAI_MAXSTACK       65500
#define LUAI_MAXCSTACK      8000
#define LUAI_FIRSTPSEUDOIDX (-10000)

#endif /* luaconf_h */
