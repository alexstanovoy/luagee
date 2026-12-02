#!/usr/bin/env bash
# Builds `luagee_capi` (`cdylib` + `staticlib`), verifies exported C symbols with `nm -D`,
# and compiles + runs `crates/luagee_capi/tests/c_smoke.c` with real `cc` against both
# `libluagee_capi.so` and `libluagee_capi.a`, both with `-fno-exceptions` and `-fexceptions`.
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd "$here"

target_dir=${CARGO_TARGET_DIR:-$here/target}
profile=${CAPI_PROFILE:-release}

if [ "$profile" = "release" ]; then
    cargo build --release -p luagee_capi
    libdir="$target_dir/release"
else
    cargo build --profile "$profile" -p luagee_capi
    libdir="$target_dir/$profile"
fi

so="$libdir/libluagee_capi.so"
archive="$libdir/libluagee_capi.a"
include_dir="$here/crates/luagee_capi/include"
smoke_src="$here/crates/luagee_capi/tests/c_smoke.c"

[ -f "$so" ] || { echo "capi_test: missing $so" >&2; exit 1; }
[ -f "$archive" ] || { echo "capi_test: missing $archive" >&2; exit 1; }

# Verify required Lua 5.1 + luagee_capi symbols are exported dynamically.
exported=$(nm -D --defined-only "$so" | awk '$2 == "T" { print $3 }')
required_symbols=(
    lua_newstate lua_close lua_newthread lua_atpanic
    lua_gettop lua_settop lua_pushvalue lua_remove lua_insert lua_replace lua_checkstack lua_xmove
    lua_isnumber lua_isstring lua_iscfunction lua_isuserdata lua_type lua_typename
    lua_equal lua_rawequal lua_lessthan
    lua_tonumber lua_tointeger lua_toboolean lua_tolstring lua_objlen
    lua_tocfunction lua_touserdata lua_tothread lua_topointer
    lua_pushnil lua_pushnumber lua_pushinteger lua_pushlstring lua_pushstring
    lua_pushvfstring lua_pushfstring
    lua_pushcclosure lua_pushboolean lua_pushlightuserdata lua_pushthread
    luagee_pushfstring_str
    lua_gettable lua_getfield lua_rawget lua_rawgeti lua_createtable lua_newuserdata
    lua_getmetatable lua_getfenv
    lua_settable lua_setfield lua_rawset lua_rawseti lua_setmetatable lua_setfenv
    lua_call lua_pcall lua_cpcall lua_load
    lua_yield lua_resume lua_status lua_gc lua_error lua_next lua_concat
    lua_getallocf lua_setallocf
    lua_getstack lua_getinfo lua_getupvalue lua_setupvalue
    luaL_newstate luaL_openlibs
    luaopen_base luaopen_table luaopen_string luaopen_math luaopen_debug luaopen_package luaopen_bit luaopen_utf8
    luaL_loadbuffer luaL_loadstring luaL_loadfile
    luaL_ref luaL_unref luaL_newmetatable luaL_checkudata
    luaL_checklstring luaL_optlstring luaL_checknumber luaL_optnumber
    luaL_checkinteger luaL_optinteger luaL_checkstack luaL_checktype luaL_checkany luaL_checkoption
    luaL_argerror luaL_typerror luaL_where luaL_error luagee_laux_error_str
    luaL_register luaL_openlib luaL_findtable luaL_getmetafield luaL_callmeta luaL_gsub
    luaL_buffinit luaL_prepbuffer luaL_addlstring luaL_addstring luaL_addchar luaL_addvalue luaL_pushresult
    luagee_default_limits luagee_newstate_with_limits luagee_set_limits luagee_get_limits
    luagee_set_keys luagee_memory_used luagee_fuel_used luagee_reset_tick_fuel
)

missing=0
for sym in "${required_symbols[@]}"; do
    if ! printf '%s\n' "$exported" | grep -qx "$sym"; then
        echo "capi_test: missing exported symbol: $sym" >&2
        missing=1
    fi
done
[ "$missing" = 0 ] || exit 1
echo "capi_test: verified ${#required_symbols[@]} exported C symbols in $(basename -- "$so")"

cc_bin=${CC:-cc}
tmpdir=$(mktemp -d "${TMPDIR:-/tmp}/luagee-capi-smoke.XXXXXX")
trap 'rm -rf -- "$tmpdir"' EXIT

# Verify public headers compile cleanly under strict C89 (-std=c89 -pedantic -Wall -Wextra -Werror).
cat > "$tmpdir/c89_headers.c" <<'EOF'
#include "luaconf.h"
#include "lua.h"
#include "lauxlib.h"
#include "lualib.h"
#include "luagee_capi.h"
int luagee_c89_header_check(void) {
    lua_Hook hook = (lua_Hook)0;
    (void)hook;
    return LUA_VERSION_NUM + LUA_MASKCALL + LUA_MASKRET + LUA_MASKLINE + LUA_MASKCOUNT;
}
EOF
"$cc_bin" -std=c89 -pedantic -Wall -Wextra -Werror -fsyntax-only -I"$include_dir" "$tmpdir/c89_headers.c"

for exc_flag in -fno-exceptions -fexceptions; do
    # Dynamic link (.so)
    dyn_bin="$tmpdir/c_smoke_dyn_${exc_flag#-}"
    "$cc_bin" -std=c11 -Wall -Wextra -Werror "$exc_flag" \
        -I"$include_dir" "$smoke_src" \
        -L"$libdir" -Wl,-rpath,"$libdir" -lluagee_capi -lm \
        -o "$dyn_bin"
    "$dyn_bin"

    # Static link (.a)
    stat_bin="$tmpdir/c_smoke_stat_${exc_flag#-}"
    "$cc_bin" -std=c11 -Wall -Wextra -Werror "$exc_flag" \
        -I"$include_dir" "$smoke_src" \
        "$archive" -lpthread -ldl -lm \
        -o "$stat_bin"
    "$stat_bin"
done

echo "capi_test: dynamic (.so) and static (.a) C smoke tests passed under -fno-exceptions and -fexceptions"
