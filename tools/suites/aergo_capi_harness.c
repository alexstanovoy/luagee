/*
 * aergo_capi_harness.c — Deterministic C11 Aergo smart-contract VM host over Lua 5.1 C-API.
 *
 * Runs 16 unmodified upstream Aergo contract test scripts (aergoio/aergo, MIT, fetched into
 * temp/suites/aergo/):
 *   Common Lua 5.1 / LuaJIT contracts (14 files — cross-checked bit-identically vs ref LuaJIT -joff):
 *     1. contract_hello.lua           2. contract_system.lua
 *     3. event.lua                    4. kvstore.lua
 *     5. all_types.lua                6. type_array.lua
 *     7. type_dynamicarray.lua        8. type_multiarray_1.lua
 *     9. type_mapkey.lua             10. type_statevarfieldupdate.lua
 *    11. feature_pcall_nested.lua    12. disabled-functions.lua
 *    13. gas_op.lua                  14. gas_bf_v4.lua
 *   luagee_capi native extensions (2 additional files — utf8 + uncatchable gas/fuel & recursion bounds):
 *    15. type_utf.lua (exercises luaopen_utf8 + json.decode + bignum userdata __gc!)
 *    16. infiniteloop.lua (exercises luagee_set_limits fuel_per_call & call_depth uncatchability!)
 *
 * Exercises: selective luaopen_{base,table,string,math,bit,utf8}, luaL_newmetatable,
 * lua_newuserdata, __index/__newindex/__gc, lua_pcall transactional state rollback,
 * luaL_error, lua_gc, lua_close, luagee_set_keys, luagee_set_limits, luagee_fuel_used.
 */

#include "capi_common.h"

#define MT_STATE_VALUE "Aergo.StateValue"
#define MT_STATE_MAP   "Aergo.StateMap"
#define MT_STATE_ARRAY "Aergo.StateArray"
#define MT_BIGNUM      "Aergo.Bignum"

#define MAX_KV         128
#define MAX_EVENTS     128
#define MAX_SNAPS      8
#define MAX_DIM        5

typedef enum ValKind {
    VK_NIL = 0,
    VK_BOOL,
    VK_NUM,
    VK_STR,
    VK_TABLE
} ValKind;

typedef struct KvField {
    char key[48];
    ValKind kind;
    int bval;
    double nval;
    char sval[128];
} KvField;

typedef struct KvEntry {
    char key[256];
    ValKind kind;
    int bval;
    double nval;
    char sval[256];
    KvField fields[8];
    int num_fields;
} KvEntry;

typedef struct EventEntry {
    char line[256];
} EventEntry;

typedef struct Snapshot {
    KvEntry kv[MAX_KV];
    int num_kv;
    int num_events;
    int64_t balance_sent;
} Snapshot;

typedef struct AergoVm {
    capi_transcript *tr;
    KvEntry kv[MAX_KV];
    int num_kv;
    EventEntry events[MAX_EVENTS];
    int num_events;
    int64_t balance_sent;
    Snapshot snaps[MAX_SNAPS];
    int snap_depth;
    uint64_t udata_created;
    uint64_t udata_finalized;
    int gc_stress;
} AergoVm;

typedef struct StateValueUd {
    char name[64];
} StateValueUd;

typedef struct StateMapUd {
    char id[64];
    char prefix[256];
    int dim;
    int cur_dim;
    int key_types[MAX_DIM];
} StateMapUd;

typedef struct StateArrayUd {
    char id[64];
    char prefix[256];
    int is_fixed;
    int dims[MAX_DIM];
    int num_dims;
    int cur_dim;
} StateArrayUd;

typedef struct BignumUd {
    int64_t val;
} BignumUd;

static int g_vm_reg_key = 0;

static AergoVm *get_vm(lua_State *L) {
    lua_pushlightuserdata(L, &g_vm_reg_key);
    lua_rawget(L, LUA_REGISTRYINDEX);
    AergoVm *vm = (AergoVm *)lua_touserdata(L, -1);
    lua_pop(L, 1);
    CAPI_CHECK(vm != NULL);
    return vm;
}

static void *aergo_alloc_udata(lua_State *L, size_t sz, const char *mt) {
    AergoVm *vm = get_vm(L);
    void *p = lua_newuserdata(L, sz);
    memset(p, 0, sz);
    luaL_getmetatable(L, mt);
    lua_setmetatable(L, -2);
    vm->udata_created += 1;
    return p;
}

static int aergo_udata_gc(lua_State *L) {
    AergoVm *vm = get_vm(L);
    vm->udata_finalized += 1;
    return 0;
}

/* -------------------------------------------------------------------------
 * Deterministic sorted KV store + transactional rollback
 * ------------------------------------------------------------------------- */

static int kv_find(AergoVm *vm, const char *key) {
    for (int i = 0; i < vm->num_kv; ++i) {
        if (strcmp(vm->kv[i].key, key) == 0) {
            return i;
        }
    }
    return -1;
}

static void kv_delete(AergoVm *vm, const char *key) {
    int idx = kv_find(vm, key);
    if (idx < 0) return;
    for (int i = idx; i + 1 < vm->num_kv; ++i) {
        vm->kv[i] = vm->kv[i + 1];
    }
    vm->num_kv -= 1;
}

static void kv_store_lua_val(lua_State *L, AergoVm *vm, const char *key, int vidx) {
    int t = lua_type(L, vidx);
    if (t == LUA_TNIL || t == LUA_TNONE) {
        kv_delete(vm, key);
        return;
    }
    int idx = kv_find(vm, key);
    if (idx < 0) {
        CAPI_CHECK(vm->num_kv < MAX_KV);
        idx = vm->num_kv++;
    }
    KvEntry *e = &vm->kv[idx];
    memset(e, 0, sizeof(*e));
    snprintf(e->key, sizeof(e->key), "%s", key);
    if (t == LUA_TBOOLEAN) {
        e->kind = VK_BOOL;
        e->bval = lua_toboolean(L, vidx);
    } else if (t == LUA_TNUMBER) {
        e->kind = VK_NUM;
        e->nval = lua_tonumber(L, vidx);
    } else if (t == LUA_TSTRING) {
        e->kind = VK_STR;
        const char *s = lua_tostring(L, vidx);
        snprintf(e->sval, sizeof(e->sval), "%s", s ? s : "");
    } else if (t == LUA_TTABLE) {
        e->kind = VK_TABLE;
        int abs_idx = (vidx > 0) ? vidx : (lua_gettop(L) + vidx + 1);
        lua_pushnil(L);
        while (lua_next(L, abs_idx) != 0) {
            if (e->num_fields < 8 && lua_type(L, -2) == LUA_TSTRING) {
                KvField *f = &e->fields[e->num_fields++];
                memset(f, 0, sizeof(*f));
                snprintf(f->key, sizeof(f->key), "%s", lua_tostring(L, -2));
                int vt = lua_type(L, -1);
                if (vt == LUA_TBOOLEAN) { f->kind = VK_BOOL; f->bval = lua_toboolean(L, -1); }
                else if (vt == LUA_TNUMBER) { f->kind = VK_NUM; f->nval = lua_tonumber(L, -1); }
                else if (vt == LUA_TSTRING) { f->kind = VK_STR; snprintf(f->sval, sizeof(f->sval), "%s", lua_tostring(L, -1)); }
            }
            lua_pop(L, 1);
        }
        /* Canonicalize field order lexicographically for cross-engine determinism. */
        for (int i = 0; i < e->num_fields; ++i) {
            for (int j = i + 1; j < e->num_fields; ++j) {
                if (strcmp(e->fields[i].key, e->fields[j].key) > 0) {
                    KvField tmp = e->fields[i];
                    e->fields[i] = e->fields[j];
                    e->fields[j] = tmp;
                }
            }
        }
    } else {
        luaL_error(L, "unsupported state value type: %s", lua_typename(L, t));
    }
}

static void kv_push_lua_val(lua_State *L, AergoVm *vm, const char *key) {
    int idx = kv_find(vm, key);
    if (idx < 0) {
        lua_pushnil(L);
        return;
    }
    const KvEntry *e = &vm->kv[idx];
    switch (e->kind) {
        case VK_NIL:   lua_pushnil(L); break;
        case VK_BOOL:  lua_pushboolean(L, e->bval); break;
        case VK_NUM:   lua_pushnumber(L, e->nval); break;
        case VK_STR:   lua_pushstring(L, e->sval); break;
        case VK_TABLE:
            lua_newtable(L);
            for (int i = 0; i < e->num_fields; ++i) {
                const KvField *f = &e->fields[i];
                if (f->kind == VK_BOOL) lua_pushboolean(L, f->bval);
                else if (f->kind == VK_NUM) lua_pushnumber(L, f->nval);
                else if (f->kind == VK_STR) lua_pushstring(L, f->sval);
                else lua_pushnil(L);
                lua_setfield(L, -2, f->key);
            }
            break;
    }
}

static void kv_hash_state_root(AergoVm *vm, const char *contract_name) {
    /* Sort KV entries by key lexicographically so state root is invariant to insertion/hash order */
    int order[MAX_KV];
    for (int i = 0; i < vm->num_kv; ++i) order[i] = i;
    for (int i = 0; i < vm->num_kv; ++i) {
        for (int j = i + 1; j < vm->num_kv; ++j) {
            if (strcmp(vm->kv[order[i]].key, vm->kv[order[j]].key) > 0) {
                int tmp = order[i]; order[i] = order[j]; order[j] = tmp;
            }
        }
    }
    capi_transcript_logf(vm->tr, "state_root contract=%s kv=%d events=%d sent=%lld",
                         contract_name, vm->num_kv, vm->num_events, (long long)vm->balance_sent);
    for (int i = 0; i < vm->num_kv; ++i) {
        const KvEntry *e = &vm->kv[order[i]];
        if (e->kind == VK_BOOL) {
            capi_transcript_logf(vm->tr, "  kv[%s]=bool:%d", e->key, e->bval);
        } else if (e->kind == VK_NUM) {
            capi_transcript_logf(vm->tr, "  kv[%s]=num:%.14g", e->key, e->nval);
        } else if (e->kind == VK_STR) {
            capi_transcript_logf(vm->tr, "  kv[%s]=str:%s", e->key, e->sval);
        } else if (e->kind == VK_TABLE) {
            capi_transcript_logf(vm->tr, "  kv[%s]=table(%d)", e->key, e->num_fields);
            for (int f = 0; f < e->num_fields; ++f) {
                const KvField *fld = &e->fields[f];
                if (fld->kind == VK_NUM)
                    capi_transcript_logf(vm->tr, "    .%s=%.14g", fld->key, fld->nval);
                else if (fld->kind == VK_STR)
                    capi_transcript_logf(vm->tr, "    .%s=%s", fld->key, fld->sval);
                else if (fld->kind == VK_BOOL)
                    capi_transcript_logf(vm->tr, "    .%s=%d", fld->key, fld->bval);
            }
        }
    }
    for (int i = 0; i < vm->num_events; ++i) {
        capi_transcript_logf(vm->tr, "  ev[%d]=%s", i, vm->events[i].line);
    }
}

/* -------------------------------------------------------------------------
 * state.value / state.map / state.array / state.var
 * ------------------------------------------------------------------------- */

static int state_value_ctor(lua_State *L) {
    aergo_alloc_udata(L, sizeof(StateValueUd), MT_STATE_VALUE);
    return 1;
}

static int state_value_get(lua_State *L) {
    AergoVm *vm = get_vm(L);
    StateValueUd *v = (StateValueUd *)luaL_checkudata(L, 1, MT_STATE_VALUE);
    char k[160];
    snprintf(k, sizeof(k), "_sv_%s", v->name);
    kv_push_lua_val(L, vm, k);
    return 1;
}

static int state_value_set(lua_State *L) {
    AergoVm *vm = get_vm(L);
    StateValueUd *v = (StateValueUd *)luaL_checkudata(L, 1, MT_STATE_VALUE);
    char k[160];
    snprintf(k, sizeof(k), "_sv_%s", v->name);
    kv_store_lua_val(L, vm, k, 2);
    return 0;
}

static int state_map_ctor(lua_State *L) {
    int dim = 1;
    if (lua_gettop(L) >= 1) {
        dim = (int)luaL_checkinteger(L, 1);
    }
    if (dim < 1 || dim > MAX_DIM) {
        return luaL_error(L, "dimension over max limit(%d): %d, state.map", MAX_DIM, dim);
    }
    StateMapUd *m = (StateMapUd *)aergo_alloc_udata(L, sizeof(StateMapUd), MT_STATE_MAP);
    m->dim = dim;
    m->cur_dim = 0;
    for (int i = 0; i < MAX_DIM; ++i) m->key_types[i] = LUA_TNONE;
    return 1;
}

static void state_map_format_key(lua_State *L, StateMapUd *m, int kidx, char out[256]) {
    AergoVm *vm = get_vm(L);
    int kt = lua_type(L, kidx);
    if (kt != LUA_TNUMBER && kt != LUA_TSTRING) {
        luaL_error(L, "invalid key type: '%s', state.map: '%s'", lua_typename(L, kt), m->id);
    }
    char meta_k[160];
    snprintf(meta_k, sizeof(meta_k), "_sv_meta-type_%.63s_%d", m->id, m->cur_dim);
    int mi = kv_find(vm, meta_k);
    if (mi >= 0) {
        int expected = (int)vm->kv[mi].nval;
        if (expected != kt) {
            luaL_error(L, "%s expected, got %s", lua_typename(L, expected), lua_typename(L, kt));
        }
    } else {
        CAPI_CHECK(vm->num_kv < MAX_KV);
        int idx = vm->num_kv++;
        KvEntry *e = &vm->kv[idx];
        memset(e, 0, sizeof(*e));
        snprintf(e->key, sizeof(e->key), "%s", meta_k);
        e->kind = VK_NUM;
        e->nval = (double)kt;
    }

    char part[96];
    if (kt == LUA_TNUMBER) {
        snprintf(part, sizeof(part), "%.14g", lua_tonumber(L, kidx));
    } else {
        snprintf(part, sizeof(part), "%.95s", lua_tostring(L, kidx));
    }
    if (m->prefix[0] != '\0') {
        snprintf(out, 256, "%.150s-%.95s", m->prefix, part);
    } else {
        snprintf(out, 256, "_sv_%.63s-%.95s", m->id, part);
    }
}

static int state_map_delete(lua_State *L) {
    AergoVm *vm = get_vm(L);
    StateMapUd *m = (StateMapUd *)luaL_checkudata(L, 1, MT_STATE_MAP);
    if (m->cur_dim + 1 < m->dim) {
        return luaL_error(L, "not permitted to set intermediate dimension of map");
    }
    char full_key[256];
    state_map_format_key(L, m, 2, full_key);
    kv_delete(vm, full_key);
    return 0;
}

static int state_map_index(lua_State *L) {
    AergoVm *vm = get_vm(L);
    StateMapUd *m = (StateMapUd *)luaL_checkudata(L, 1, MT_STATE_MAP);
    if (lua_type(L, 2) == LUA_TSTRING && strcmp(lua_tostring(L, 2), "delete") == 0) {
        lua_pushcfunction(L, state_map_delete);
        return 1;
    }
    char full_key[256];
    state_map_format_key(L, m, 2, full_key);
    if (m->cur_dim + 1 < m->dim) {
        StateMapUd *sub = (StateMapUd *)aergo_alloc_udata(L, sizeof(StateMapUd), MT_STATE_MAP);
        *sub = *m;
        sub->cur_dim = m->cur_dim + 1;
        snprintf(sub->prefix, sizeof(sub->prefix), "%s", full_key);
        return 1;
    }
    kv_push_lua_val(L, vm, full_key);
    return 1;
}

static int state_map_newindex(lua_State *L) {
    AergoVm *vm = get_vm(L);
    StateMapUd *m = (StateMapUd *)luaL_checkudata(L, 1, MT_STATE_MAP);
    if (m->cur_dim + 1 < m->dim) {
        return luaL_error(L, "not permitted to set intermediate dimension of map");
    }
    char full_key[256];
    state_map_format_key(L, m, 2, full_key);
    kv_store_lua_val(L, vm, full_key, 3);
    return 0;
}

static int state_array_ctor(lua_State *L) {
    int nargs = lua_gettop(L);
    if (nargs > MAX_DIM) {
        return luaL_error(L, "dimension over max limit(%d): %d, state.array", MAX_DIM, nargs);
    }
    StateArrayUd *a = (StateArrayUd *)aergo_alloc_udata(L, sizeof(StateArrayUd), MT_STATE_ARRAY);
    if (nargs == 0) {
        a->is_fixed = 0;
        a->num_dims = 1;
        a->dims[0] = 0;
    } else {
        a->is_fixed = 1;
        a->num_dims = nargs;
        for (int i = 0; i < nargs; ++i) {
            a->dims[i] = (int)luaL_checkinteger(L, i + 1);
            if (a->dims[i] <= 0) {
                return luaL_error(L, "invalid array length");
            }
        }
    }
    a->cur_dim = 0;
    return 1;
}

static int state_array_get_len(AergoVm *vm, StateArrayUd *a) {
    if (a->is_fixed) {
        return a->dims[a->cur_dim];
    }
    char lk[160];
    snprintf(lk, sizeof(lk), "_sv_meta-len_%s", a->id);
    int idx = kv_find(vm, lk);
    return (idx >= 0) ? (int)vm->kv[idx].nval : 0;
}

static void state_array_set_len(AergoVm *vm, StateArrayUd *a, int new_len) {
    char lk[160];
    snprintf(lk, sizeof(lk), "_sv_meta-len_%s", a->id);
    int idx = kv_find(vm, lk);
    if (idx < 0) {
        CAPI_CHECK(vm->num_kv < MAX_KV);
        idx = vm->num_kv++;
    }
    KvEntry *e = &vm->kv[idx];
    memset(e, 0, sizeof(*e));
    snprintf(e->key, sizeof(e->key), "%s", lk);
    e->kind = VK_NUM;
    e->nval = (double)new_len;
}

static int state_array_length(lua_State *L) {
    AergoVm *vm = get_vm(L);
    StateArrayUd *a = (StateArrayUd *)luaL_checkudata(L, 1, MT_STATE_ARRAY);
    lua_pushinteger(L, state_array_get_len(vm, a));
    return 1;
}

static int state_array_append(lua_State *L) {
    AergoVm *vm = get_vm(L);
    StateArrayUd *a = (StateArrayUd *)luaL_checkudata(L, 1, MT_STATE_ARRAY);
    if (a->is_fixed) {
        return luaL_error(L, "the fixed array cannot use 'append' method");
    }
    int len = state_array_get_len(vm, a) + 1;
    state_array_set_len(vm, a, len);
    char key[160];
    snprintf(key, sizeof(key), "_sv_%s-%d", a->id, len);
    kv_store_lua_val(L, vm, key, 2);
    return 0;
}

static int state_array_iter_next(lua_State *L) {
    AergoVm *vm = get_vm(L);
    StateArrayUd *a = (StateArrayUd *)luaL_checkudata(L, 1, MT_STATE_ARRAY);
    int idx = (int)luaL_checkinteger(L, 2) + 1;
    int len = state_array_get_len(vm, a);
    if (idx > len) {
        return 0;
    }
    lua_pushinteger(L, idx);
    char key[256];
    if (a->prefix[0] != '\0') snprintf(key, sizeof(key), "%.220s-%d", a->prefix, idx);
    else snprintf(key, sizeof(key), "_sv_%.63s-%d", a->id, idx);

    if (a->cur_dim + 1 < a->num_dims) {
        StateArrayUd *sub = (StateArrayUd *)aergo_alloc_udata(L, sizeof(StateArrayUd), MT_STATE_ARRAY);
        *sub = *a;
        sub->cur_dim = a->cur_dim + 1;
        snprintf(sub->prefix, sizeof(sub->prefix), "%s", key);
    } else {
        kv_push_lua_val(L, vm, key);
    }
    return 2;
}

static int state_array_ipairs(lua_State *L) {
    luaL_checkudata(L, 1, MT_STATE_ARRAY);
    lua_pushcfunction(L, state_array_iter_next);
    lua_pushvalue(L, 1);
    lua_pushinteger(L, 0);
    return 3;
}

static int state_array_index(lua_State *L) {
    AergoVm *vm = get_vm(L);
    StateArrayUd *a = (StateArrayUd *)luaL_checkudata(L, 1, MT_STATE_ARRAY);
    if (lua_type(L, 2) == LUA_TSTRING) {
        const char *m = lua_tostring(L, 2);
        if (strcmp(m, "length") == 0) { lua_pushcfunction(L, state_array_length); return 1; }
        if (strcmp(m, "append") == 0) { lua_pushcfunction(L, state_array_append); return 1; }
        if (strcmp(m, "ipairs") == 0) { lua_pushcfunction(L, state_array_ipairs); return 1; }
        return luaL_error(L, "unknown array method '%s'", m);
    }
    int idx = (int)luaL_checkinteger(L, 2);
    int len = state_array_get_len(vm, a);
    if (a->cur_dim + 1 < a->num_dims) {
        /* Return sub-array proxy (note: type_multiarray_1 tests array[0]:append(2) expecting fixed-array error) */
        StateArrayUd *sub = (StateArrayUd *)aergo_alloc_udata(L, sizeof(StateArrayUd), MT_STATE_ARRAY);
        *sub = *a;
        sub->cur_dim = a->cur_dim + 1;
        if (a->prefix[0] != '\0') snprintf(sub->prefix, sizeof(sub->prefix), "%.220s-%d", a->prefix, idx);
        else snprintf(sub->prefix, sizeof(sub->prefix), "_sv_%.63s-%d", a->id, idx);
        return 1;
    }
    if (idx < 1 || idx > len) {
        return luaL_error(L, "index out of range: %d (len %d)", idx, len);
    }
    char key[256];
    if (a->prefix[0] != '\0') snprintf(key, sizeof(key), "%.220s-%d", a->prefix, idx);
    else snprintf(key, sizeof(key), "_sv_%.63s-%d", a->id, idx);
    kv_push_lua_val(L, vm, key);
    return 1;
}

static int state_array_newindex(lua_State *L) {
    AergoVm *vm = get_vm(L);
    StateArrayUd *a = (StateArrayUd *)luaL_checkudata(L, 1, MT_STATE_ARRAY);
    if (a->cur_dim + 1 < a->num_dims) {
        return luaL_error(L, "not permitted to set intermediate dimension of array");
    }
    int idx = (int)luaL_checkinteger(L, 2);
    int len = state_array_get_len(vm, a);
    if (idx < 1 || idx > len) {
        return luaL_error(L, "index out of range: %d (len %d)", idx, len);
    }
    char key[256];
    if (a->prefix[0] != '\0') snprintf(key, sizeof(key), "%.220s-%d", a->prefix, idx);
    else snprintf(key, sizeof(key), "_sv_%.63s-%d", a->id, idx);
    kv_store_lua_val(L, vm, key, 3);
    return 0;
}

static int state_var(lua_State *L) {
    luaL_checktype(L, 1, LUA_TTABLE);
    lua_pushnil(L);
    while (lua_next(L, 1) != 0) {
        const char *name = luaL_checkstring(L, -2);
        if (lua_getmetatable(L, -1)) {
            luaL_getmetatable(L, MT_STATE_VALUE);
            int is_val = lua_rawequal(L, -1, -2);
            lua_pop(L, 1);

            luaL_getmetatable(L, MT_STATE_MAP);
            int is_map = lua_rawequal(L, -1, -2);
            lua_pop(L, 1);

            luaL_getmetatable(L, MT_STATE_ARRAY);
            int is_arr = lua_rawequal(L, -1, -2);
            lua_pop(L, 2);

            if (is_val) {
                StateValueUd *v = (StateValueUd *)lua_touserdata(L, -1);
                snprintf(v->name, sizeof(v->name), "%s", name);
            } else if (is_map) {
                StateMapUd *m = (StateMapUd *)lua_touserdata(L, -1);
                snprintf(m->id, sizeof(m->id), "%s", name);
            } else if (is_arr) {
                StateArrayUd *a = (StateArrayUd *)lua_touserdata(L, -1);
                snprintf(a->id, sizeof(a->id), "%s", name);
            }
        }
        lua_pushvalue(L, -1);
        lua_setglobal(L, name);
        lua_pop(L, 1);
    }
    return 0;
}

/* -------------------------------------------------------------------------
 * abi / system / contract / json / bignum / sandboxed globals
 * ------------------------------------------------------------------------- */

static int abi_noop(lua_State *L) {
    (void)L;
    return 0;
}

static int sys_get_sender(lua_State *L) { lua_pushstring(L, "AmSenderDeterministic0000000000000000000000000001"); return 1; }
static int sys_get_txhash(lua_State *L) { lua_pushstring(L, "0xdeadbeef00000000000000000000000000000000000000000000000000000042"); return 1; }
static int sys_get_contract_id(lua_State *L) { lua_pushstring(L, "AmContractDeterministic00000000000000000000000001"); return 1; }
static int sys_get_timestamp(lua_State *L) { lua_pushinteger(L, 1700000000); return 1; }
static int sys_get_blockheight(lua_State *L) { lua_pushinteger(L, 123456); return 1; }
static int sys_version(lua_State *L) { lua_pushinteger(L, 4); return 1; }
static int sys_to_address(lua_State *L) {
    const char *pk = luaL_checkstring(L, 1);
    lua_pushfstring(L, "AmAddr_%s", pk);
    return 1;
}
static int sys_to_pubkey(lua_State *L) {
    const char *ad = luaL_checkstring(L, 1);
    lua_pushfstring(L, "PubKey_%s", ad);
    return 1;
}
static int sys_get_item(lua_State *L) {
    AergoVm *vm = get_vm(L);
    const char *k = luaL_checkstring(L, 1);
    kv_push_lua_val(L, vm, k);
    return 1;
}
static int sys_set_item(lua_State *L) {
    AergoVm *vm = get_vm(L);
    const char *k = luaL_checkstring(L, 1);
    kv_store_lua_val(L, vm, k, 2);
    return 0;
}
static int sys_print(lua_State *L) {
    AergoVm *vm = get_vm(L);
    int n = lua_gettop(L);
    for (int i = 1; i <= n; ++i) {
        if (lua_isboolean(L, i))
            capi_transcript_logf(vm->tr, "sys_print=%s", lua_toboolean(L, i) ? "true" : "false");
        else if (lua_isstring(L, i))
            capi_transcript_logf(vm->tr, "sys_print=%s", lua_tostring(L, i));
    }
    return 0;
}

static int contract_event(lua_State *L) {
    AergoVm *vm = get_vm(L);
    CAPI_CHECK(vm->num_events < MAX_EVENTS);
    char buf[256];
    int pos = 0;
    int n = lua_gettop(L);
    for (int i = 1; i <= n; ++i) {
        if (i > 1 && pos < 250) buf[pos++] = ',';
        int t = lua_type(L, i);
        if (t == LUA_TSTRING) pos += snprintf(buf + pos, sizeof(buf) - (size_t)pos, "%s", lua_tostring(L, i));
        else if (t == LUA_TNUMBER) pos += snprintf(buf + pos, sizeof(buf) - (size_t)pos, "%.14g", lua_tonumber(L, i));
        else if (t == LUA_TBOOLEAN) pos += snprintf(buf + pos, sizeof(buf) - (size_t)pos, "%s", lua_toboolean(L, i) ? "true" : "false");
        else if (t == LUA_TNIL) pos += snprintf(buf + pos, sizeof(buf) - (size_t)pos, "nil");
        else pos += snprintf(buf + pos, sizeof(buf) - (size_t)pos, "<%s>", lua_typename(L, t));
        if (pos >= 255) { pos = 255; break; }
    }
    buf[pos] = '\0';
    snprintf(vm->events[vm->num_events++].line, sizeof(vm->events[0].line), "%s", buf);
    return 0;
}

static int contract_send(lua_State *L) {
    AergoVm *vm = get_vm(L);
    const char *to = luaL_checkstring(L, 1);
    const char *amt = luaL_checkstring(L, 2);
    vm->balance_sent += 1;
    CAPI_CHECK(vm->num_events < MAX_EVENTS);
    snprintf(vm->events[vm->num_events++].line, sizeof(vm->events[0].line), "send:%s:%s", to, amt);
    return 0;
}

static int contract_call(lua_State *L) {
    /* Self-contract dispatch: contract.call(addr, fn_name, args...) */
    (void)luaL_checkstring(L, 1);
    const char *fn = luaL_checkstring(L, 2);
    int nargs = lua_gettop(L) - 2;
    lua_getglobal(L, fn);
    if (!lua_isfunction(L, -1)) {
        return luaL_error(L, "contract function not found: %s", fn);
    }
    for (int i = 0; i < nargs; ++i) {
        lua_pushvalue(L, 3 + i);
    }
    lua_call(L, nargs, LUA_MULTRET);
    return lua_gettop(L) - (nargs + 2);
}

static int aergo_tx_pcall(lua_State *L) {
    AergoVm *vm = get_vm(L);
    int argc = lua_gettop(L);
    if (argc < 1) {
        return luaL_error(L, "pcall: not enough arguments");
    }
    CAPI_CHECK(vm->snap_depth < MAX_SNAPS);
    Snapshot *s = &vm->snaps[vm->snap_depth++];
    memcpy(s->kv, vm->kv, sizeof(KvEntry) * (size_t)vm->num_kv);
    s->num_kv = vm->num_kv;
    s->num_events = vm->num_events;
    s->balance_sent = vm->balance_sent;

    int rc = lua_pcall(L, argc - 1, LUA_MULTRET, 0);
    vm->snap_depth -= 1;
    if (rc != LUA_OK) {
        /* Rollback KV state and drop events on error, just like aergo/contract/vm.c! */
        memcpy(vm->kv, s->kv, sizeof(KvEntry) * (size_t)s->num_kv);
        vm->num_kv = s->num_kv;
        vm->num_events = s->num_events;
        vm->balance_sent = s->balance_sent;
        if (rc == LUA_ERRMEM) {
            return lua_error(L);
        }
    }
    lua_pushboolean(L, rc == LUA_OK);
    lua_insert(L, 1);
    return lua_gettop(L);
}

/* Minimal JSON string decoder supporting \uXXXX escapes for type_utf.lua */
static int json_decode(lua_State *L) {
    size_t len = 0;
    const char *s = luaL_checklstring(L, 1, &len);
    if (len >= 2 && s[0] == '"' && s[len - 1] == '"') {
        char out[512];
        size_t o = 0;
        for (size_t i = 1; i + 1 < len && o + 4 < sizeof(out); ++i) {
            if (s[i] == '\\' && i + 5 < len - 1 && s[i + 1] == 'u') {
                unsigned cp = 0;
                for (int k = 0; k < 4; ++k) {
                    char c = s[i + 2 + (size_t)k];
                    cp <<= 4;
                    if (c >= '0' && c <= '9') cp |= (unsigned)(c - '0');
                    else if (c >= 'a' && c <= 'f') cp |= (unsigned)(c - 'a' + 10);
                    else if (c >= 'A' && c <= 'F') cp |= (unsigned)(c - 'A' + 10);
                }
                if (cp < 0x80) {
                    out[o++] = (char)cp;
                } else if (cp < 0x800) {
                    out[o++] = (char)(0xC0u | (cp >> 6));
                    out[o++] = (char)(0x80u | (cp & 0x3Fu));
                } else {
                    out[o++] = (char)(0xE0u | (cp >> 12));
                    out[o++] = (char)(0x80u | ((cp >> 6) & 0x3Fu));
                    out[o++] = (char)(0x80u | (cp & 0x3Fu));
                }
                i += 5;
            } else {
                out[o++] = s[i];
            }
        }
        lua_pushlstring(L, out, o);
        return 1;
    }
    return luaL_error(L, "unsupported json literal");
}

static int bignum_number(lua_State *L) {
    int64_t v = (int64_t)luaL_checknumber(L, 1);
    BignumUd *b = (BignumUd *)aergo_alloc_udata(L, sizeof(BignumUd), MT_BIGNUM);
    b->val = v;
    return 1;
}

static int bignum_tobyte(lua_State *L) {
    BignumUd *b = (BignumUd *)luaL_checkudata(L, 1, MT_BIGNUM);
    if (b->val < 0) {
        return luaL_error(L, "cannot convert negative number to byte");
    }
    uint64_t u = (uint64_t)b->val;
    if (u == 0) {
        char z = 0;
        lua_pushlstring(L, &z, 1);
        return 1;
    }
    char tmp[8];
    int n = 0;
    while (u > 0) {
        tmp[n++] = (char)(u & 0xFFu);
        u >>= 8;
    }
    char out[8];
    for (int i = 0; i < n; ++i) {
        out[i] = tmp[n - 1 - i];
    }
    lua_pushlstring(L, out, (size_t)n);
    return 1;
}

static int disabled_fn_stub(lua_State *L) {
    const char *name = lua_tostring(L, lua_upvalueindex(1));
    return luaL_error(L, "function '%s' not supported", name ? name : "unknown");
}

/* Aergo hardfork v4 tostring: never leaks 0x... hex addresses */
static int aergo_tostring(lua_State *L) {
    luaL_checkany(L, 1);
    if (luaL_callmeta(L, 1, "__tostring")) {
        return 1;
    }
    switch (lua_type(L, 1)) {
        case LUA_TNUMBER:
            lua_pushvalue(L, 1);
            lua_tostring(L, -1);
            return 1;
        case LUA_TSTRING:
            lua_pushvalue(L, 1);
            return 1;
        case LUA_TBOOLEAN:
            lua_pushstring(L, lua_toboolean(L, 1) ? "true" : "false");
            return 1;
        case LUA_TNIL:
            lua_pushliteral(L, "nil");
            return 1;
        default:
            lua_pushstring(L, luaL_typename(L, 1));
            return 1;
    }
}

static lua_State *open_aergo_state(capi_run_mode mode, AergoVm *vm, uint64_t fuel_call, uint64_t fuel_tick, int use_tx_pcall) {
    lua_State *L = capi_create_state(mode, 0x414552474f0001ULL, fuel_call, fuel_tick, 32u * 1024u * 1024u, 0);

    /* Selective standard library opening matching Aergo VM (never io/os/debug/package!) */
#ifdef HARNESS_LUAGEE
    luaopen_base(L);   lua_settop(L, 0);
    luaopen_table(L);  lua_settop(L, 0);
    luaopen_string(L); lua_settop(L, 0);
    luaopen_math(L);   lua_settop(L, 0);
    luaopen_bit(L);    lua_settop(L, 0);
    luaopen_utf8(L);   lua_settop(L, 0);
#else
    lua_pushcfunction(L, luaopen_base);   lua_call(L, 0, 0);
    lua_pushcfunction(L, luaopen_table);  lua_call(L, 0, 0);
    lua_pushcfunction(L, luaopen_string); lua_call(L, 0, 0);
    lua_pushcfunction(L, luaopen_math);   lua_call(L, 0, 0);
#ifdef HARNESS_REF_LUAJIT
    lua_pushcfunction(L, luaopen_bit);    lua_call(L, 0, 0);
    lua_pushcfunction(L, luaopen_jit);    lua_call(L, 0, 0);
    CAPI_CHECK(luaL_dostring(L, "assert(jit and jit.off); jit.off()") == LUA_OK);
#endif
#endif

    lua_pushlightuserdata(L, &g_vm_reg_key);
    lua_pushlightuserdata(L, vm);
    lua_rawset(L, LUA_REGISTRYINDEX);

    /* Metatables with __gc */
    luaL_newmetatable(L, MT_STATE_VALUE);
    lua_newtable(L);
    lua_pushcfunction(L, state_value_get); lua_setfield(L, -2, "get");
    lua_pushcfunction(L, state_value_set); lua_setfield(L, -2, "set");
    lua_setfield(L, -2, "__index");
    lua_pushcfunction(L, aergo_udata_gc);  lua_setfield(L, -2, "__gc");
    lua_pop(L, 1);

    luaL_newmetatable(L, MT_STATE_MAP);
    lua_pushcfunction(L, state_map_index);    lua_setfield(L, -2, "__index");
    lua_pushcfunction(L, state_map_newindex); lua_setfield(L, -2, "__newindex");
    lua_pushcfunction(L, aergo_udata_gc);     lua_setfield(L, -2, "__gc");
    lua_pop(L, 1);

    luaL_newmetatable(L, MT_STATE_ARRAY);
    lua_pushcfunction(L, state_array_index);    lua_setfield(L, -2, "__index");
    lua_pushcfunction(L, state_array_newindex); lua_setfield(L, -2, "__newindex");
    lua_pushcfunction(L, aergo_udata_gc);       lua_setfield(L, -2, "__gc");
    lua_pop(L, 1);

    luaL_newmetatable(L, MT_BIGNUM);
    lua_pushcfunction(L, aergo_udata_gc); lua_setfield(L, -2, "__gc");
    lua_pop(L, 1);

    static const luaL_Reg state_lib[] = {
        {"var", state_var},
        {"value", state_value_ctor},
        {"map", state_map_ctor},
        {"array", state_array_ctor},
        {NULL, NULL}
    };
    luaL_register(L, "state", state_lib); lua_pop(L, 1);

    static const luaL_Reg abi_lib[] = {
        {"register", abi_noop},
        {"register_view", abi_noop},
        {"payable", abi_noop},
        {NULL, NULL}
    };
    luaL_register(L, "abi", abi_lib); lua_pop(L, 1);

    static const luaL_Reg sys_lib[] = {
        {"getSender", sys_get_sender},
        {"getTxhash", sys_get_txhash},
        {"getContractID", sys_get_contract_id},
        {"getTimestamp", sys_get_timestamp},
        {"getBlockheight", sys_get_blockheight},
        {"getItem", sys_get_item},
        {"setItem", sys_set_item},
        {"version", sys_version},
        {"toAddress", sys_to_address},
        {"toPubKey", sys_to_pubkey},
        {"print", sys_print},
        {NULL, NULL}
    };
    luaL_register(L, "system", sys_lib); lua_pop(L, 1);

    static const luaL_Reg contract_lib[] = {
        {"event", contract_event},
        {"send", contract_send},
        {"call", contract_call},
        {"pcall", aergo_tx_pcall},
        {NULL, NULL}
    };
    luaL_register(L, "contract", contract_lib); lua_pop(L, 1);

    static const luaL_Reg json_lib[] = {{"decode", json_decode}, {NULL, NULL}};
    luaL_register(L, "json", json_lib); lua_pop(L, 1);

    static const luaL_Reg bignum_lib[] = {
        {"number", bignum_number},
        {"tobyte", bignum_tobyte},
        {NULL, NULL}
    };
    luaL_register(L, "bignum", bignum_lib); lua_pop(L, 1);

    /* Apply Aergo hardfork v4 sandbox restrictions */
    static const char *disabled_globals[] = {
        "os", "io", "debug", "jit", "ffi", "coroutine", "package",
        "collectgarbage", "gcinfo", "module", "require", "dofile",
        "load", "loadlib", "loadfile", "loadstring", "print",
        "getmetatable", "setmetatable", "rawget", "rawset", "rawequal",
        NULL
    };
    for (int i = 0; disabled_globals[i] != NULL; ++i) {
        lua_pushnil(L);
        lua_setglobal(L, disabled_globals[i]);
    }
    lua_getglobal(L, "string");
    lua_pushnil(L);
    lua_setfield(L, -2, "dump");
    lua_pop(L, 1);

    static const char *stub_globals[] = {"newproxy", "setfenv", "getfenv", NULL};
    for (int i = 0; stub_globals[i] != NULL; ++i) {
        lua_pushstring(L, stub_globals[i]);
        lua_pushcclosure(L, disabled_fn_stub, 1);
        lua_setglobal(L, stub_globals[i]);
    }

    lua_pushcfunction(L, aergo_tostring);
    lua_setglobal(L, "tostring");

    if (use_tx_pcall) {
        lua_pushcfunction(L, aergo_tx_pcall);
        lua_setglobal(L, "pcall");
    }

    return L;
}

static void call_fn_ok(lua_State *L, AergoVm *vm, const char *fn, int nargs, int nret) {
    lua_getglobal(L, fn);
    if (nargs > 0) lua_insert(L, -(nargs + 1));
    if (lua_pcall(L, nargs, nret, 0) != LUA_OK) {
        fprintf(stderr, "FATAL: Aergo call %s failed: %s\n", fn, lua_tostring(L, -1));
        exit(1);
    }
    if (vm->gc_stress) {
        lua_gc(L, LUA_GCCOLLECT, 0);
    }
}

static void log_stack_val(capi_transcript *tr, lua_State *L, int idx, const char *tag) {
    int t = lua_type(L, idx);
    if (t == LUA_TNIL) capi_transcript_logf(tr, "%s=nil", tag);
    else if (t == LUA_TBOOLEAN) capi_transcript_logf(tr, "%s=bool:%d", tag, lua_toboolean(L, idx));
    else if (t == LUA_TNUMBER) capi_transcript_logf(tr, "%s=num:%.14g", tag, lua_tonumber(L, idx));
    else if (t == LUA_TSTRING) capi_transcript_logf(tr, "%s=str:%s", tag, lua_tostring(L, idx));
    else capi_transcript_logf(tr, "%s=type:%s", tag, lua_typename(L, t));
}

typedef struct AergoStats {
    char common_sha[65];
    char full_sha[65];
    uint64_t common_fuel;
    uint64_t full_fuel;
    uint64_t udata_gc;
    uint64_t contracts;
} AergoStats;

static AergoVm *aergo_vm_new(capi_transcript *tr, capi_run_mode mode) {
    AergoVm *vm = (AergoVm *)calloc(1, sizeof(AergoVm));
    CAPI_CHECK(vm != NULL);
    vm->tr = tr;
    vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
    return vm;
}

static AergoStats run_aergo_suite(const char *suite_dir, capi_run_mode mode, const char *label) {
    capi_transcript tr;
    capi_transcript_init(&tr, 0);
    AergoStats st;
    memset(&st, 0, sizeof(st));
    char path[1024];
    AergoVm *vm = aergo_vm_new(&tr, mode);

    /* 1. contract_hello.lua */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/contract_hello.lua");
        capi_load_and_run_file(L, path);
        lua_pushstring(L, "Aergo");
        call_fn_ok(L, vm, "hello", 1, 1);
        log_stack_val(&tr, L, -1, "hello");
        lua_pop(L, 1);
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 2. contract_system.lua */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/contract_system.lua");
        capi_load_and_run_file(L, path);
        call_fn_ok(L, vm, "testState", 0, 6);
        for (int i = 1; i <= 6; ++i) log_stack_val(&tr, L, i, "sys");
        lua_settop(L, 0);
        call_fn_ok(L, vm, "get_version", 0, 1);
        log_stack_val(&tr, L, -1, "ver"); lua_pop(L, 1);
        lua_pushstring(L, "pk01"); call_fn_ok(L, vm, "to_address", 1, 1);
        log_stack_val(&tr, L, -1, "addr"); lua_pop(L, 1);
        lua_pushstring(L, "ad01"); call_fn_ok(L, vm, "to_pubkey", 1, 1);
        log_stack_val(&tr, L, -1, "pk"); lua_pop(L, 1);
        kv_hash_state_root(vm, "contract_system");
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 3. event.lua */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/event.lua");
        capi_load_and_run_file(L, path);
        call_fn_ok(L, vm, "test_ev", 0, 0);
        kv_hash_state_root(vm, "event");
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 4. kvstore.lua */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/kvstore.lua");
        capi_load_and_run_file(L, path);
        lua_pushstring(L, "alice"); call_fn_ok(L, vm, "inc", 1, 0);
        lua_pushstring(L, "alice"); call_fn_ok(L, vm, "inc", 1, 0);
        lua_pushstring(L, "bob"); lua_pushinteger(L, 99); call_fn_ok(L, vm, "set", 2, 0);
        lua_pushstring(L, "vault-1"); call_fn_ok(L, vm, "setname", 1, 0);
        lua_pushstring(L, "alice"); call_fn_ok(L, vm, "get", 1, 1);
        log_stack_val(&tr, L, -1, "kv.alice"); lua_pop(L, 1);
        call_fn_ok(L, vm, "getname", 0, 1);
        log_stack_val(&tr, L, -1, "kv.name"); lua_pop(L, 1);
        kv_hash_state_root(vm, "kvstore");
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 5. all_types.lua */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/all_types.lua");
        capi_load_and_run_file(L, path);
        lua_pushstring(L, "aergo-v4"); call_fn_ok(L, vm, "value_set", 1, 0);
        lua_pushstring(L, "k1"); lua_pushinteger(L, 42); call_fn_ok(L, vm, "map_set", 2, 0);
        lua_pushstring(L, "first"); call_fn_ok(L, vm, "array_append", 1, 0);
        lua_pushstring(L, "second"); call_fn_ok(L, vm, "array_append", 1, 0);
        lua_pushinteger(L, 1); lua_pushstring(L, "FIRST"); call_fn_ok(L, vm, "array_set", 2, 0);
        call_fn_ok(L, vm, "value_get", 0, 1); log_stack_val(&tr, L, -1, "all.val"); lua_pop(L, 1);
        lua_pushstring(L, "k1"); call_fn_ok(L, vm, "map_get", 1, 1); log_stack_val(&tr, L, -1, "all.map"); lua_pop(L, 1);
        lua_pushinteger(L, 1); call_fn_ok(L, vm, "array_get", 1, 1); log_stack_val(&tr, L, -1, "all.arr1"); lua_pop(L, 1);
        call_fn_ok(L, vm, "array_length", 0, 1); log_stack_val(&tr, L, -1, "all.len"); lua_pop(L, 1);
        kv_hash_state_root(vm, "all_types");
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 6. type_array.lua */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/type_array.lua");
        capi_load_and_run_file(L, path);
        lua_pushinteger(L, 2); call_fn_ok(L, vm, "inc", 1, 0);
        lua_pushinteger(L, 2); call_fn_ok(L, vm, "inc", 1, 0);
        lua_pushinteger(L, 5); lua_pushstring(L, "five"); call_fn_ok(L, vm, "set", 2, 0);
        call_fn_ok(L, vm, "len", 0, 1); log_stack_val(&tr, L, -1, "arr.len"); lua_pop(L, 1);
        call_fn_ok(L, vm, "iter", 0, 1);
        for (int i = 1; i <= 10; ++i) {
            lua_rawgeti(L, -1, i);
            log_stack_val(&tr, L, -1, "arr.it");
            lua_pop(L, 1);
        }
        lua_pop(L, 1);
        kv_hash_state_root(vm, "type_array");
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 7. type_dynamicarray.lua */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/type_dynamicarray.lua");
        capi_load_and_run_file(L, path);
        lua_pushinteger(L, 10); call_fn_ok(L, vm, "Append", 1, 0);
        lua_pushinteger(L, 20); call_fn_ok(L, vm, "Append", 1, 0);
        lua_pushinteger(L, 2); lua_pushinteger(L, 200); call_fn_ok(L, vm, "Set", 2, 0);
        lua_pushinteger(L, 2); call_fn_ok(L, vm, "Get", 1, 1); log_stack_val(&tr, L, -1, "darr.2"); lua_pop(L, 1);
        call_fn_ok(L, vm, "Length", 0, 1); log_stack_val(&tr, L, -1, "darr.len"); lua_pop(L, 1);
        kv_hash_state_root(vm, "type_dynamicarray");
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 8. type_multiarray_1.lua (including seterror() C-API luaL_error checks!) */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/type_multiarray_1.lua");
        capi_load_and_run_file(L, path);
        call_fn_ok(L, vm, "inc", 0, 0);
        call_fn_ok(L, vm, "inc", 0, 0);
        lua_pushstring(L, "AmSenderDeterministic0000000000000000000000000001");
        call_fn_ok(L, vm, "query", 1, 6);
        for (int i = 1; i <= 6; ++i) log_stack_val(&tr, L, i, "multi.q");
        lua_settop(L, 0);
        call_fn_ok(L, vm, "iter", 0, 1);
        lua_getfield(L, -1, "1,10"); log_stack_val(&tr, L, -1, "multi.1_10"); lua_pop(L, 1);
        lua_getfield(L, -1, "10,5"); log_stack_val(&tr, L, -1, "multi.10_5"); lua_pop(L, 1);
        lua_pop(L, 1);
        call_fn_ok(L, vm, "seterror", 0, 0);
        call_fn_ok(L, vm, "del", 0, 0);
        kv_hash_state_root(vm, "type_multiarray_1");
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 9. type_mapkey.lua */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/type_mapkey.lua");
        capi_load_and_run_file(L, path);
        lua_pushstring(L, "alpha"); lua_pushinteger(L, 7); call_fn_ok(L, vm, "setCount", 2, 0);
        lua_pushstring(L, "beta");  lua_pushinteger(L, 8); call_fn_ok(L, vm, "setCount", 2, 0);
        lua_pushstring(L, "alpha"); call_fn_ok(L, vm, "delCount", 1, 0);
        lua_pushstring(L, "alpha"); call_fn_ok(L, vm, "getCount", 1, 1); log_stack_val(&tr, L, -1, "mk.a"); lua_pop(L, 1);
        lua_pushstring(L, "beta");  call_fn_ok(L, vm, "getCount", 1, 1); log_stack_val(&tr, L, -1, "mk.b"); lua_pop(L, 1);
        kv_hash_state_root(vm, "type_mapkey");
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 10. type_statevarfieldupdate.lua */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/type_statevarfieldupdate.lua");
        capi_load_and_run_file(L, path);
        call_fn_ok(L, vm, "constructor", 0, 0);
        lua_pushinteger(L, 99); call_fn_ok(L, vm, "InvalidUpdateAge", 1, 0);
        call_fn_ok(L, vm, "GetPerson", 0, 1);
        lua_getfield(L, -1, "age"); log_stack_val(&tr, L, -1, "person.age1"); lua_pop(L, 2);
        lua_pushinteger(L, 42); call_fn_ok(L, vm, "ValidUpdateAge", 1, 0);
        call_fn_ok(L, vm, "GetPerson", 0, 1);
        lua_getfield(L, -1, "age"); log_stack_val(&tr, L, -1, "person.age2"); lua_pop(L, 2);
        kv_hash_state_root(vm, "type_statevarfieldupdate");
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 11. feature_pcall_nested.lua (transactional rollback across nested pcall + contract.call!) */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/feature_pcall_nested.lua");
        capi_load_and_run_file(L, path);
        lua_pushstring(L, "AmSelf");
        lua_pushstring(L, "AmDest");
        call_fn_ok(L, vm, "pcall1", 2, 0);
        lua_pushstring(L, "AmSelf");
        call_fn_ok(L, vm, "map", 1, 1);
        log_stack_val(&tr, L, -1, "nested.map"); lua_pop(L, 1);
        /* Only the middle pcall3 succeeds; both pcall2 calls assert(false) and roll back their sends! */
        CAPI_CHECK(vm->balance_sent == 1);
        kv_hash_state_root(vm, "feature_pcall_nested");
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 12. disabled-functions.lua */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/disabled-functions.lua");
        capi_load_and_run_file(L, path);
        call_fn_ok(L, vm, "check_disabled_functions", 0, 0);
        capi_transcript_logf(&tr, "disabled_functions=ok");
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 13. gas_op.lua */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/gas_op.lua");
        capi_load_and_run_file(L, path);
        call_fn_ok(L, vm, "main", 0, 0);
        lua_getglobal(L, "T"); log_stack_val(&tr, L, -1, "gas_op.T"); lua_pop(L, 1);
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 14. gas_bf_v4.lua */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 31, 1ULL << 32, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/gas_bf_v4.lua");
        capi_load_and_run_file(L, path);
        call_fn_ok(L, vm, "main", 0, 0);
        lua_getglobal(L, "s2"); log_stack_val(&tr, L, -1, "gas_bf_v4.s2"); lua_pop(L, 1);
        st.common_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* Snapshot common SHA-256 across the 14 Lua 5.1 / LuaJIT shared contracts */
    capi_transcript common_copy = tr;
    capi_transcript_finish(&common_copy, st.common_sha);
    st.full_fuel = st.common_fuel;

#ifdef HARNESS_LUAGEE
    /* 15. type_utf.lua (native luaopen_utf8 + json.decode + bignum userdata __gc!) */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        lua_State *L = open_aergo_state(mode, vm, 1ULL << 28, 1ULL << 30, 1);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/type_utf.lua");
        capi_load_and_run_file(L, path);
        call_fn_ok(L, vm, "query", 0, 0);
        call_fn_ok(L, vm, "query2", 0, 2);
        log_stack_val(&tr, L, -2, "utf.q2a");
        log_stack_val(&tr, L, -1, "utf.q2b");
        lua_pop(L, 2);
        lua_getglobal(L, "query3");
        int rc = lua_pcall(L, 0, 1, 0);
        CAPI_CHECK(rc == LUA_ERRRUN);
        capi_transcript_logf(&tr, "utf.q3_err=%d", rc);
        lua_pop(L, 1);
        st.full_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == 3 && vm->udata_finalized == 3);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }

    /* 16. infiniteloop.lua (luagee_set_limits fuel_per_call & call_depth uncatchability!) */
    {
        memset(vm, 0, sizeof(*vm)); vm->tr = &tr; vm->gc_stress = (mode == CAPI_MODE_GC_STRESS);
        /* Keep native luagee pcall here to verify pcall(infiniteLoop) CANNOT catch fuel exhaustion! */
        lua_State *L = open_aergo_state(mode, vm, 50000ULL, 500000ULL, 0);
        capi_join_path(path, sizeof(path), suite_dir, "contract/vm_dummy/test_files/infiniteloop.lua");
        capi_load_and_run_file(L, path);

        lua_getglobal(L, "infiniteLoop");
        int rc1 = lua_pcall(L, 0, 1, 0);
        const char *err1 = lua_tostring(L, -1);
        CAPI_CHECK(rc1 == LUA_ERRRUN && err1 != NULL && strstr(err1, "fuel") != NULL);
        lua_pop(L, 1);

        lua_getglobal(L, "infiniteCall");
        int rc2 = lua_pcall(L, 0, 1, 0);
        CAPI_CHECK(rc2 == LUA_ERRRUN);
        lua_pop(L, 1);

        lua_getglobal(L, "catch");
        int rc3 = lua_pcall(L, 0, 2, 0);
        /* Fuel exhaustion is uncatchable by Lua pcall! */
        const char *err3 = lua_tostring(L, -1);
        CAPI_CHECK(rc3 == LUA_ERRRUN && err3 != NULL && strstr(err3, "fuel") != NULL);
        lua_pop(L, 1);

        capi_transcript_logf(&tr, "infiniteloop rc1=%d rc2=%d rc3=%d", rc1, rc2, rc3);
        st.full_fuel += capi_fuel_used(L);
        lua_close(L);
        CAPI_CHECK(vm->udata_created == vm->udata_finalized);
        st.udata_gc += vm->udata_finalized;
        st.contracts += 1;
    }
#endif

    free(vm);
    capi_transcript_finish(&tr, st.full_sha);
    printf("%s: engine=%s contracts=%llu udata_gc=%llu common_fuel=%llu full_fuel=%llu common_sha256=%s full_sha256=%s\n",
           label, capi_engine_name(),
           (unsigned long long)st.contracts,
           (unsigned long long)st.udata_gc,
           (unsigned long long)st.common_fuel,
           (unsigned long long)st.full_fuel,
           st.common_sha,
           st.full_sha);
    return st;
}

int main(int argc, char **argv) {
    capi_sha256_selftest();
    if (argc < 2) {
        fprintf(stderr, "usage: %s <aergo-suite-dir>\n", argv[0]);
        return 2;
    }
    const char *suite_dir = argv[1];

#ifdef HARNESS_LUAGEE
    AergoStats a  = run_aergo_suite(suite_dir, CAPI_MODE_SEED_A,    "seed-A");
    AergoStats b  = run_aergo_suite(suite_dir, CAPI_MODE_SEED_B,    "seed-B");
    AergoStats gc = run_aergo_suite(suite_dir, CAPI_MODE_GC_STRESS, "gc-stress");

    if (strcmp(a.common_sha, b.common_sha) != 0 || strcmp(a.full_sha, b.full_sha) != 0 ||
        a.common_fuel != b.common_fuel || a.full_fuel != b.full_fuel || a.udata_gc != b.udata_gc) {
        fprintf(stderr, "FAIL: Aergo Seed A != Seed B\n");
        return 1;
    }
    if (strcmp(a.common_sha, gc.common_sha) != 0 || strcmp(a.full_sha, gc.full_sha) != 0 ||
        a.udata_gc != gc.udata_gc) {
        fprintf(stderr, "FAIL: Aergo Seed A != GC stress\n");
        return 1;
    }
#else
    (void)run_aergo_suite(suite_dir, CAPI_MODE_SEED_A, capi_engine_name());
#endif
    return 0;
}
