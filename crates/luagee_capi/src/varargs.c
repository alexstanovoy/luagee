/*
 * varargs.c -- Strict C89 variadic ABI shims for lua_pushvfstring, lua_pushfstring, and luaL_error.
 *
 * Parses ONLY Lua 5.1's restricted format specifiers (%%, %s, %f, %p, %d, %c) without ever calling
 * libc vsnprintf/sprintf: zero %n memory writes, exact Lua number formatting, no 4 KiB truncation.
 */

#include <stdarg.h>
#include <stddef.h>
#include <string.h>

#include "lua.h"
#include "lauxlib.h"

extern void *luagee_fmt_begin(lua_State *L);
extern int luagee_fmt_append_bytes(lua_State *L, void *ctx, const char *s, size_t len);
extern int luagee_fmt_append_cstr(lua_State *L, void *ctx, const char *s);
extern int luagee_fmt_append_char(lua_State *L, void *ctx, int ch);
extern int luagee_fmt_append_int(lua_State *L, void *ctx, int n);
extern int luagee_fmt_append_number(lua_State *L, void *ctx, double n);
extern int luagee_fmt_append_ptr(lua_State *L, void *ctx, const void *p);
extern const char *luagee_fmt_finish(lua_State *L, void *ctx);

static void *luagee_vfstring_build(lua_State *L, const char *fmt, va_list argp) {
    void *ctx = luagee_fmt_begin(L);
    const char *p = fmt;
    if (ctx == NULL) {
        return NULL;
    }
    for (;;) {
        const char *e = strchr(p, '%');
        if (e == NULL) {
            size_t rem = strlen(p);
            if (rem > 0) {
                (void)luagee_fmt_append_bytes(L, ctx, p, rem);
            }
            break;
        }
        if (e > p) {
            if (luagee_fmt_append_bytes(L, ctx, p, (size_t)(e - p)) != 0) {
                break;
            }
        }
        if (e[1] == '\0') {
            (void)luagee_fmt_append_bytes(L, ctx, "%", 1);
            break;
        }
        switch (e[1]) {
            case 's': {
                const char *s = va_arg(argp, const char *);
                if (luagee_fmt_append_cstr(L, ctx, s) != 0) {
                    return ctx;
                }
                break;
            }
            case 'c': {
                int ch = va_arg(argp, int);
                if (luagee_fmt_append_char(L, ctx, ch) != 0) {
                    return ctx;
                }
                break;
            }
            case 'd': {
                int n = va_arg(argp, int);
                if (luagee_fmt_append_int(L, ctx, n) != 0) {
                    return ctx;
                }
                break;
            }
            case 'f': {
                double n = va_arg(argp, double);
                if (luagee_fmt_append_number(L, ctx, n) != 0) {
                    return ctx;
                }
                break;
            }
            case 'p': {
                const void *ptr = va_arg(argp, const void *);
                if (luagee_fmt_append_ptr(L, ctx, ptr) != 0) {
                    return ctx;
                }
                break;
            }
            case '%': {
                if (luagee_fmt_append_bytes(L, ctx, "%", 1) != 0) {
                    return ctx;
                }
                break;
            }
            default: {
                char lit[2];
                lit[0] = '%';
                lit[1] = e[1];
                if (luagee_fmt_append_bytes(L, ctx, lit, 2) != 0) {
                    return ctx;
                }
                break;
            }
        }
        p = e + 2;
    }
    return ctx;
}

#ifdef LUAGEE_VARARGS_INTERNAL
#define LUAGEE_VFSTRING_SYM luagee_c_pushvfstring
#define LUAGEE_FSTRING_SYM  luagee_c_pushfstring
#define LUAGEE_LERROR_SYM   luagee_c_lerror
extern const char *luagee_c_pushvfstring(lua_State *L, const char *fmt, va_list argp);
extern const char *luagee_c_pushfstring(lua_State *L, const char *fmt, ...);
extern int luagee_c_lerror(lua_State *L, const char *fmt, ...);
#else
#define LUAGEE_VFSTRING_SYM lua_pushvfstring
#define LUAGEE_FSTRING_SYM  lua_pushfstring
#define LUAGEE_LERROR_SYM   luaL_error
#endif

LUA_API const char *LUAGEE_VFSTRING_SYM(lua_State *L, const char *fmt, va_list argp) {
    void *ctx;
    if (L == NULL) {
        return NULL;
    }
    if (fmt == NULL) {
        lua_pushnil(L);
        return NULL;
    }
    ctx = luagee_vfstring_build(L, fmt, argp);
    return luagee_fmt_finish(L, ctx);
}

LUA_API const char *LUAGEE_FSTRING_SYM(lua_State *L, const char *fmt, ...) {
    void *ctx;
    va_list argp;
    if (L == NULL) {
        return NULL;
    }
    if (fmt == NULL) {
        lua_pushnil(L);
        return NULL;
    }
    va_start(argp, fmt);
    ctx = luagee_vfstring_build(L, fmt, argp);
    va_end(argp);
    return luagee_fmt_finish(L, ctx);
}

LUALIB_API int LUAGEE_LERROR_SYM(lua_State *L, const char *fmt, ...) {
    void *ctx;
    va_list argp;
    luaL_where(L, 1);
    if (fmt == NULL) {
        lua_pushlstring(L, "", 0);
    } else {
        va_start(argp, fmt);
        ctx = luagee_vfstring_build(L, fmt, argp);
        va_end(argp);
        (void)luagee_fmt_finish(L, ctx);
    }
    lua_concat(L, 2);
    return lua_error(L);
}
