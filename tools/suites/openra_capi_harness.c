/*
 * openra_capi_harness.c — Deterministic C11 OpenRA engine host harness over Lua 5.1 C-API.
 *
 * Runs 8 unmodified upstream OpenRA Lua scripts (GPL-3.0, fetched at runtime into temp/suites/openra/):
 *   - mods/common/scripts/utils.lua
 *   - mods/cnc/scripts/campaign.lua
 *   - mods/ra/scripts/campaign.lua
 *   - 5 complete campaign missions: gdi01, gdi02, gdi03, nod01, soviet01
 *   - Plus campaign helpers: InitializeAttackAircraft, GetAirstrikeTarget, RebuildUnit, MoveAndHunt, OnAnyDamaged
 *
 * Exercises: luaL_newmetatable, lua_newuserdata, __index/__newindex/__add/__sub/__eq/__tostring/__gc,
 * lua_pushcclosure (upvalues), luaL_ref/luaL_unref, lua_pcall, lua_gc, lua_close, luagee_set_keys,
 * luagee_set_limits, luagee_fuel_used.
 */

#include "capi_common.h"

#define MT_CPOS   "OpenRA.CPos"
#define MT_CVEC   "OpenRA.CVec"
#define MT_WPOS   "OpenRA.WPos"
#define MT_WVEC   "OpenRA.WVec"
#define MT_WDIST  "OpenRA.WDist"
#define MT_ACTOR  "OpenRA.Actor"
#define MT_PLAYER "OpenRA.Player"

#define MAX_PLAYERS   8
#define MAX_ACTORS    256
#define MAX_OBJS      16
#define MAX_TRIGGERS  512
#define MAX_ACTIONS   32
#define MAX_GROUP     16
#define MAX_PASSENGERS 8

typedef struct CPos { int x, y; } CPos;
typedef struct CVec { int x, y; } CVec;
typedef struct WPos { int x, y, z; } WPos;
typedef struct WVec { int x, y, z; } WVec;
typedef struct WDist { int len; } WDist;

typedef struct ActorProxy { int actor_id; } ActorProxy;
typedef struct PlayerProxy { int player_id; } PlayerProxy;

typedef struct Objective {
    int id;
    char desc[128];
    char kind[32];
    int required;
    int completed;
    int failed;
} Objective;

typedef struct PlayerData {
    int id;
    char name[32];
    Objective objs[MAX_OBJS];
    int num_objs;
    int won;
    int lost;
} PlayerData;

typedef enum ActionKind {
    ACT_MOVE = 1,
    ACT_ATTACK_MOVE,
    ACT_CALL_FUNC,
    ACT_WAIT,
    ACT_DESTROY,
    ACT_BUILD
} ActionKind;

typedef struct ActorAction {
    ActionKind kind;
    int tx, ty;
    int wait_ticks;
    int fn_ref;
    char build_types[12][24];
    int build_count;
} ActorAction;

typedef struct ActorData {
    int id;
    char type[40];
    int owner_id;
    int cx, cy;
    int wx, wy, wz;
    int facing;
    int is_dead;
    int is_in_world;
    int health;
    int max_health;
    int can_hunt;
    int can_repair;
    int is_building;
    int is_named;
    int passengers[MAX_PASSENGERS];
    int num_passengers;
    ActorAction queue[MAX_ACTIONS];
    int q_head;
    int q_tail;
    int idle_fired;
} ActorData;

typedef enum TriggerKind {
    TRIG_NONE = 0,
    TRIG_DELAY,
    TRIG_ON_IDLE,
    TRIG_ON_KILLED,
    TRIG_ON_ALL_KILLED,
    TRIG_ON_ALL_REMOVED,
    TRIG_ON_DAMAGED,
    TRIG_ON_CAPTURE,
    TRIG_ON_FOOTPRINT,
    TRIG_ON_OBJ_COMPLETED,
    TRIG_ON_OBJ_FAILED,
    TRIG_ON_PLAYER_WON,
    TRIG_ON_PLAYER_LOST
} TriggerKind;

typedef struct TriggerEntry {
    int id;
    TriggerKind kind;
    int active;
    int due_tick;
    int target_id;
    int group[MAX_GROUP];
    int group_len;
    int cell_x, cell_y;
    int fn_ref;
} TriggerEntry;

typedef struct World {
    capi_transcript *tr;
    uint64_t rng;
    int game_time;
    PlayerData players[MAX_PLAYERS];
    int num_players;
    ActorData actors[MAX_ACTORS];
    int num_actors;
    TriggerEntry triggers[MAX_TRIGGERS];
    int num_triggers;
    uint64_t udata_created;
    uint64_t udata_finalized;
    int gc_stress;
} World;

static int g_world_reg_key = 0;

static World *get_world(lua_State *L) {
    lua_pushlightuserdata(L, &g_world_reg_key);
    lua_rawget(L, LUA_REGISTRYINDEX);
    World *w = (World *)lua_touserdata(L, -1);
    lua_pop(L, 1);
    CAPI_CHECK(w != NULL);
    return w;
}

static void *alloc_udata(lua_State *L, size_t sz, const char *mt) {
    World *w = get_world(L);
    void *p = lua_newuserdata(L, sz);
    memset(p, 0, sz);
    luaL_getmetatable(L, mt);
    lua_setmetatable(L, -2);
    w->udata_created += 1;
    return p;
}

static int udata_gc(lua_State *L) {
    World *w = get_world(L);
    w->udata_finalized += 1;
    return 0;
}

static void push_cpos(lua_State *L, int x, int y) {
    CPos *p = (CPos *)alloc_udata(L, sizeof(CPos), MT_CPOS);
    p->x = x;
    p->y = y;
}

static void push_cvec(lua_State *L, int x, int y) {
    CVec *v = (CVec *)alloc_udata(L, sizeof(CVec), MT_CVEC);
    v->x = x;
    v->y = y;
}

static void push_wpos(lua_State *L, int x, int y, int z) {
    WPos *p = (WPos *)alloc_udata(L, sizeof(WPos), MT_WPOS);
    p->x = x;
    p->y = y;
    p->z = z;
}

static void push_wvec(lua_State *L, int x, int y, int z) {
    WVec *v = (WVec *)alloc_udata(L, sizeof(WVec), MT_WVEC);
    v->x = x;
    v->y = y;
    v->z = z;
}

static void push_wdist(lua_State *L, int len) {
    WDist *d = (WDist *)alloc_udata(L, sizeof(WDist), MT_WDIST);
    d->len = len;
}

static void push_actor(lua_State *L, int actor_id) {
    ActorProxy *a = (ActorProxy *)alloc_udata(L, sizeof(ActorProxy), MT_ACTOR);
    a->actor_id = actor_id;
}

static void push_player(lua_State *L, int player_id) {
    PlayerProxy *p = (PlayerProxy *)alloc_udata(L, sizeof(PlayerProxy), MT_PLAYER);
    p->player_id = player_id;
}

static int is_building_type(const char *t) {
    return strcmp(t, "pyle") == 0 || strcmp(t, "fact") == 0 || strcmp(t, "nuke") == 0 ||
           strcmp(t, "proc") == 0 || strcmp(t, "hand") == 0 || strcmp(t, "sam") == 0 ||
           strcmp(t, "afld") == 0 || strcmp(t, "pbox") == 0 || strcmp(t, "v01") == 0 ||
           strcmp(t, "v19") == 0 || strcmp(t, "bridge1") == 0;
}

static int is_mobile_type(const char *t) {
    return strcmp(t, "e1") == 0 || strcmp(t, "e2") == 0 || strcmp(t, "e3") == 0 ||
           strcmp(t, "e6") == 0 || strcmp(t, "jeep") == 0 || strcmp(t, "bggy") == 0 ||
           strcmp(t, "mcv") == 0 || strcmp(t, "yak") == 0 || strcmp(t, "lst") == 0 ||
           strcmp(t, "c3") == 0 || strcmp(t, "c6") == 0 || strcmp(t, "c9") == 0 ||
           strcmp(t, "chan") == 0;
}

static int world_add_player(World *w, const char *name) {
    CAPI_CHECK(w->num_players < MAX_PLAYERS);
    int id = w->num_players++;
    PlayerData *p = &w->players[id];
    memset(p, 0, sizeof(*p));
    p->id = id;
    snprintf(p->name, sizeof(p->name), "%s", name);
    return id;
}

static int world_find_player(World *w, const char *name) {
    for (int i = 0; i < w->num_players; ++i) {
        if (strcmp(w->players[i].name, name) == 0) {
            return i;
        }
    }
    return world_add_player(w, name);
}

static int world_add_actor(World *w, const char *type, int owner_id, int cx, int cy, int in_world, int is_named) {
    CAPI_CHECK(w->num_actors < MAX_ACTORS);
    int id = w->num_actors++;
    ActorData *a = &w->actors[id];
    memset(a, 0, sizeof(*a));
    a->id = id;
    snprintf(a->type, sizeof(a->type), "%s", type);
    a->owner_id = owner_id;
    a->cx = cx;
    a->cy = cy;
    a->wx = cx * 1024 + 512;
    a->wy = cy * 1024 + 512;
    a->wz = 0;
    a->facing = 0;
    a->is_dead = 0;
    a->is_in_world = in_world;
    a->max_health = is_building_type(type) ? 400 : 100;
    a->health = a->max_health;
    a->can_hunt = is_mobile_type(type) && strcmp(type, "mcv") != 0 && strcmp(type, "lst") != 0;
    a->can_repair = is_building_type(type);
    a->is_building = is_building_type(type);
    a->is_named = is_named;
    return id;
}

static int world_add_trigger(World *w, TriggerKind kind, int fn_ref) {
    CAPI_CHECK(w->num_triggers < MAX_TRIGGERS);
    int id = w->num_triggers++;
    TriggerEntry *t = &w->triggers[id];
    memset(t, 0, sizeof(*t));
    t->id = id + 1;
    t->kind = kind;
    t->active = 1;
    t->target_id = -1;
    t->fn_ref = fn_ref;
    return id;
}

static void invoke_ref(lua_State *L, int fn_ref, int nargs) {
    lua_rawgeti(L, LUA_REGISTRYINDEX, fn_ref);
    if (nargs > 0) {
        lua_insert(L, -(nargs + 1));
    }
    if (lua_pcall(L, nargs, 0, 0) != LUA_OK) {
        fprintf(stderr, "FATAL: OpenRA callback error: %s\n", lua_tostring(L, -1));
        exit(1);
    }
}

static void fire_footprint_triggers(lua_State *L, World *w, int actor_id) {
    ActorData *a = &w->actors[actor_id];
    for (int i = 0; i < w->num_triggers; ++i) {
        TriggerEntry *t = &w->triggers[i];
        if (!t->active || t->kind != TRIG_ON_FOOTPRINT) {
            continue;
        }
        if (t->cell_x == a->cx && t->cell_y == a->cy) {
            capi_transcript_logf(w->tr, "t=%d footprint_trigger id=%d actor=%d(%s) cell=(%d,%d)",
                                 w->game_time, t->id, a->id, a->type, a->cx, a->cy);
            push_actor(L, a->id);
            lua_pushinteger(L, t->id);
            invoke_ref(L, t->fn_ref, 2);
        }
    }
}

static void kill_actor(lua_State *L, World *w, int actor_id) {
    ActorData *a = &w->actors[actor_id];
    if (a->is_dead) {
        return;
    }
    a->is_dead = 1;
    a->is_in_world = 0;
    a->health = 0;
    capi_transcript_logf(w->tr, "t=%d actor_killed id=%d type=%s owner=%s",
                         w->game_time, a->id, a->type, w->players[a->owner_id].name);

    for (int i = 0; i < w->num_triggers; ++i) {
        TriggerEntry *t = &w->triggers[i];
        if (!t->active) {
            continue;
        }
        if (t->kind == TRIG_ON_KILLED && t->target_id == actor_id) {
            t->active = 0;
            int ref = t->fn_ref;
            t->fn_ref = LUA_NOREF;
            push_actor(L, actor_id);
            invoke_ref(L, ref, 1);
            luaL_unref(L, LUA_REGISTRYINDEX, ref);
        } else if (t->kind == TRIG_ON_ALL_KILLED || t->kind == TRIG_ON_ALL_REMOVED) {
            int all_done = 1;
            int contains = 0;
            for (int k = 0; k < t->group_len; ++k) {
                int gid = t->group[k];
                if (gid == actor_id) {
                    contains = 1;
                }
                if (t->kind == TRIG_ON_ALL_KILLED) {
                    if (!w->actors[gid].is_dead) {
                        all_done = 0;
                    }
                } else {
                    if (w->actors[gid].is_in_world && !w->actors[gid].is_dead) {
                        all_done = 0;
                    }
                }
            }
            if (contains && all_done) {
                t->active = 0;
                int ref = t->fn_ref;
                t->fn_ref = LUA_NOREF;
                invoke_ref(L, ref, 0);
                luaL_unref(L, LUA_REGISTRYINDEX, ref);
            }
        }
    }
}

static void damage_actor(lua_State *L, World *w, int actor_id, int attacker_id, int dmg) {
    ActorData *a = &w->actors[actor_id];
    if (a->is_dead) {
        return;
    }
    a->health -= dmg;
    if (a->health < 1) {
        a->health = 1;
    }
    capi_transcript_logf(w->tr, "t=%d actor_damaged id=%d type=%s hp=%d/%d",
                         w->game_time, a->id, a->type, a->health, a->max_health);
    for (int i = 0; i < w->num_triggers; ++i) {
        TriggerEntry *t = &w->triggers[i];
        if (!t->active || t->kind != TRIG_ON_DAMAGED || t->target_id != actor_id) {
            continue;
        }
        push_actor(L, actor_id);
        push_actor(L, attacker_id >= 0 ? attacker_id : actor_id);
        lua_pushinteger(L, dmg);
        invoke_ref(L, t->fn_ref, 3);
    }
}

static void capture_actor(lua_State *L, World *w, int actor_id, int new_owner_id) {
    ActorData *a = &w->actors[actor_id];
    if (a->is_dead) {
        return;
    }
    int old_owner = a->owner_id;
    a->owner_id = new_owner_id;
    capi_transcript_logf(w->tr, "t=%d actor_captured id=%d type=%s from=%s to=%s",
                         w->game_time, a->id, a->type,
                         w->players[old_owner].name, w->players[new_owner_id].name);
    for (int i = 0; i < w->num_triggers; ++i) {
        TriggerEntry *t = &w->triggers[i];
        if (!t->active || t->kind != TRIG_ON_CAPTURE || t->target_id != actor_id) {
            continue;
        }
        t->active = 0;
        int ref = t->fn_ref;
        t->fn_ref = LUA_NOREF;
        push_actor(L, actor_id);
        push_player(L, new_owner_id);
        push_player(L, old_owner);
        invoke_ref(L, ref, 3);
        luaL_unref(L, LUA_REGISTRYINDEX, ref);
    }
}

/* -------------------------------------------------------------------------
 * Geometry userdata metatables: CPos, CVec, WPos, WVec, WDist
 * ------------------------------------------------------------------------- */

static int cpos_add(lua_State *L) {
    CPos *a = (CPos *)luaL_checkudata(L, 1, MT_CPOS);
    CVec *b = (CVec *)luaL_checkudata(L, 2, MT_CVEC);
    push_cpos(L, a->x + b->x, a->y + b->y);
    return 1;
}

static int cpos_sub(lua_State *L) {
    CPos *a = (CPos *)luaL_checkudata(L, 1, MT_CPOS);
    if (lua_getmetatable(L, 2)) {
        luaL_getmetatable(L, MT_CVEC);
        int is_cvec = lua_rawequal(L, -1, -2);
        lua_pop(L, 2);
        if (is_cvec) {
            CVec *b = (CVec *)lua_touserdata(L, 2);
            push_cpos(L, a->x - b->x, a->y - b->y);
            return 1;
        }
    }
    CPos *b = (CPos *)luaL_checkudata(L, 2, MT_CPOS);
    push_cvec(L, a->x - b->x, a->y - b->y);
    return 1;
}

static int cpos_eq(lua_State *L) {
    CPos *a = (CPos *)luaL_checkudata(L, 1, MT_CPOS);
    CPos *b = (CPos *)luaL_checkudata(L, 2, MT_CPOS);
    lua_pushboolean(L, a->x == b->x && a->y == b->y);
    return 1;
}

static int cpos_index(lua_State *L) {
    CPos *a = (CPos *)luaL_checkudata(L, 1, MT_CPOS);
    const char *k = luaL_checkstring(L, 2);
    if (strcmp(k, "X") == 0) { lua_pushinteger(L, a->x); return 1; }
    if (strcmp(k, "Y") == 0) { lua_pushinteger(L, a->y); return 1; }
    lua_pushnil(L);
    return 1;
}

static int cpos_tostring(lua_State *L) {
    CPos *a = (CPos *)luaL_checkudata(L, 1, MT_CPOS);
    lua_pushfstring(L, "CPos(%d,%d)", a->x, a->y);
    return 1;
}

static int cvec_new(lua_State *L) {
    int x = (int)luaL_checkinteger(L, 1);
    int y = (int)luaL_checkinteger(L, 2);
    push_cvec(L, x, y);
    return 1;
}

static int cvec_eq(lua_State *L) {
    CVec *a = (CVec *)luaL_checkudata(L, 1, MT_CVEC);
    CVec *b = (CVec *)luaL_checkudata(L, 2, MT_CVEC);
    lua_pushboolean(L, a->x == b->x && a->y == b->y);
    return 1;
}

static int cvec_tostring(lua_State *L) {
    CVec *a = (CVec *)luaL_checkudata(L, 1, MT_CVEC);
    lua_pushfstring(L, "CVec(%d,%d)", a->x, a->y);
    return 1;
}

static int wpos_add(lua_State *L) {
    WPos *a = (WPos *)luaL_checkudata(L, 1, MT_WPOS);
    WVec *b = (WVec *)luaL_checkudata(L, 2, MT_WVEC);
    push_wpos(L, a->x + b->x, a->y + b->y, a->z + b->z);
    return 1;
}

static int wpos_sub(lua_State *L) {
    WPos *a = (WPos *)luaL_checkudata(L, 1, MT_WPOS);
    WPos *b = (WPos *)luaL_checkudata(L, 2, MT_WPOS);
    push_wvec(L, a->x - b->x, a->y - b->y, a->z - b->z);
    return 1;
}

static int wpos_eq(lua_State *L) {
    WPos *a = (WPos *)luaL_checkudata(L, 1, MT_WPOS);
    WPos *b = (WPos *)luaL_checkudata(L, 2, MT_WPOS);
    lua_pushboolean(L, a->x == b->x && a->y == b->y && a->z == b->z);
    return 1;
}

static int wpos_tostring(lua_State *L) {
    WPos *a = (WPos *)luaL_checkudata(L, 1, MT_WPOS);
    lua_pushfstring(L, "WPos(%d,%d,%d)", a->x, a->y, a->z);
    return 1;
}

static int wvec_new(lua_State *L) {
    int x = (int)luaL_checkinteger(L, 1);
    int y = (int)luaL_checkinteger(L, 2);
    int z = (int)luaL_optinteger(L, 3, 0);
    push_wvec(L, x, y, z);
    return 1;
}

static int wvec_index(lua_State *L) {
    WVec *v = (WVec *)luaL_checkudata(L, 1, MT_WVEC);
    const char *k = luaL_checkstring(L, 2);
    if (strcmp(k, "X") == 0) { lua_pushinteger(L, v->x); return 1; }
    if (strcmp(k, "Y") == 0) { lua_pushinteger(L, v->y); return 1; }
    if (strcmp(k, "Z") == 0) { lua_pushinteger(L, v->z); return 1; }
    if (strcmp(k, "Facing") == 0) {
        /* Deterministic integer octant facing (0..1023) without libm atan2 variance. */
        int facing = 0;
        if (v->x > 0 && v->y == 0) facing = 256;
        else if (v->x < 0 && v->y == 0) facing = 768;
        else if (v->y > 0) facing = (v->x >= 0) ? 384 : 640;
        else facing = (v->x >= 0) ? 128 : 896;
        lua_pushinteger(L, facing);
        return 1;
    }
    lua_pushnil(L);
    return 1;
}

static int wvec_tostring(lua_State *L) {
    WVec *v = (WVec *)luaL_checkudata(L, 1, MT_WVEC);
    lua_pushfstring(L, "WVec(%d,%d,%d)", v->x, v->y, v->z);
    return 1;
}

static int wdist_new(lua_State *L) {
    int len = (int)luaL_checkinteger(L, 1);
    push_wdist(L, len);
    return 1;
}

/* -------------------------------------------------------------------------
 * Actor methods (bound via lua_pushcclosure with actor_id upvalue!)
 * ------------------------------------------------------------------------- */

static void actor_enqueue(ActorData *a, ActorAction act) {
    CAPI_CHECK(a->q_tail < MAX_ACTIONS);
    a->queue[a->q_tail++] = act;
    a->idle_fired = 0;
}

static int actor_m_has_property(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    const char *prop = luaL_checkstring(L, 1);
    ActorData *a = &w->actors[aid];
    int res = 0;
    if (strcmp(prop, "Hunt") == 0) res = a->can_hunt;
    else if (strcmp(prop, "StartBuildingRepairs") == 0) res = a->can_repair;
    else if (strcmp(prop, "Health") == 0) res = !a->is_dead;
    lua_pushboolean(L, res);
    return 1;
}

static int actor_m_move(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    CPos *dest = (CPos *)luaL_checkudata(L, 1, MT_CPOS);
    ActorAction act;
    memset(&act, 0, sizeof(act));
    act.kind = ACT_MOVE;
    act.tx = dest->x;
    act.ty = dest->y;
    act.fn_ref = LUA_NOREF;
    actor_enqueue(&w->actors[aid], act);
    capi_transcript_logf(w->tr, "t=%d actor=%d(%s) move(%d,%d)",
                         w->game_time, aid, w->actors[aid].type, dest->x, dest->y);
    return 0;
}

static int actor_m_attack_move(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    CPos *dest = (CPos *)luaL_checkudata(L, 1, MT_CPOS);
    ActorAction act;
    memset(&act, 0, sizeof(act));
    act.kind = ACT_ATTACK_MOVE;
    act.tx = dest->x;
    act.ty = dest->y;
    act.fn_ref = LUA_NOREF;
    actor_enqueue(&w->actors[aid], act);
    capi_transcript_logf(w->tr, "t=%d actor=%d(%s) attack_move(%d,%d)",
                         w->game_time, aid, w->actors[aid].type, dest->x, dest->y);
    return 0;
}

static int actor_m_hunt(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    capi_transcript_logf(w->tr, "t=%d actor=%d(%s) hunt", w->game_time, aid, w->actors[aid].type);
    return 0;
}

static int actor_m_attack(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    ActorProxy *tgt = (ActorProxy *)luaL_checkudata(L, 1, MT_ACTOR);
    capi_transcript_logf(w->tr, "t=%d actor=%d(%s) attack target=%d(%s)",
                         w->game_time, aid, w->actors[aid].type,
                         tgt->actor_id, w->actors[tgt->actor_id].type);
    return 0;
}

static int actor_m_return_to_base(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    int af = -1;
    if (!lua_isnoneornil(L, 1)) {
        ActorProxy *p = (ActorProxy *)luaL_checkudata(L, 1, MT_ACTOR);
        af = p->actor_id;
    }
    capi_transcript_logf(w->tr, "t=%d actor=%d(%s) rtb af=%d",
                         w->game_time, aid, w->actors[aid].type, af);
    return 0;
}

static int actor_m_can_target(lua_State *L) {
    World *w = get_world(L);
    ActorProxy *tgt = (ActorProxy *)luaL_checkudata(L, 1, MT_ACTOR);
    lua_pushboolean(L, !w->actors[tgt->actor_id].is_dead && w->actors[tgt->actor_id].is_in_world);
    return 1;
}

static int actor_m_kill(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    kill_actor(L, w, aid);
    return 0;
}

static int actor_m_panic(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    capi_transcript_logf(w->tr, "t=%d actor=%d(%s) panic", w->game_time, aid, w->actors[aid].type);
    return 0;
}

static int actor_m_load_passenger(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    ActorProxy *p = (ActorProxy *)luaL_checkudata(L, 1, MT_ACTOR);
    ActorData *tr = &w->actors[aid];
    CAPI_CHECK(tr->num_passengers < MAX_PASSENGERS);
    tr->passengers[tr->num_passengers++] = p->actor_id;
    capi_transcript_logf(w->tr, "t=%d transport=%d load passenger=%d(%s)",
                         w->game_time, aid, p->actor_id, w->actors[p->actor_id].type);
    return 0;
}

static int actor_m_unload_passenger(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    ActorData *tr = &w->actors[aid];
    CAPI_CHECK(tr->num_passengers > 0);
    int pid = tr->passengers[--tr->num_passengers];
    capi_transcript_logf(w->tr, "t=%d transport=%d unload passenger=%d(%s)",
                         w->game_time, aid, pid, w->actors[pid].type);
    push_actor(L, pid);
    return 1;
}

static int actor_m_move_into_world(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    CPos *pos = (CPos *)luaL_checkudata(L, 1, MT_CPOS);
    ActorData *a = &w->actors[aid];
    a->cx = pos->x;
    a->cy = pos->y;
    a->wx = pos->x * 1024 + 512;
    a->wy = pos->y * 1024 + 512;
    a->is_in_world = 1;
    capi_transcript_logf(w->tr, "t=%d actor=%d(%s) move_into_world(%d,%d)",
                         w->game_time, aid, a->type, pos->x, pos->y);
    return 0;
}

static int actor_m_call_func(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    luaL_checktype(L, 1, LUA_TFUNCTION);
    lua_pushvalue(L, 1);
    int ref = luaL_ref(L, LUA_REGISTRYINDEX);
    ActorAction act;
    memset(&act, 0, sizeof(act));
    act.kind = ACT_CALL_FUNC;
    act.fn_ref = ref;
    actor_enqueue(&w->actors[aid], act);
    return 0;
}

static int actor_m_wait(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    int ticks = (int)luaL_checkinteger(L, 1);
    ActorAction act;
    memset(&act, 0, sizeof(act));
    act.kind = ACT_WAIT;
    act.wait_ticks = ticks;
    act.fn_ref = LUA_NOREF;
    actor_enqueue(&w->actors[aid], act);
    return 0;
}

static int actor_m_destroy(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    ActorAction act;
    memset(&act, 0, sizeof(act));
    act.kind = ACT_DESTROY;
    act.fn_ref = LUA_NOREF;
    actor_enqueue(&w->actors[aid], act);
    return 0;
}

static int actor_m_build(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    luaL_checktype(L, 1, LUA_TTABLE);
    ActorAction act;
    memset(&act, 0, sizeof(act));
    act.kind = ACT_BUILD;
    act.wait_ticks = 10;
    act.fn_ref = LUA_NOREF;
    int n = (int)lua_objlen(L, 1);
    for (int i = 1; i <= n && act.build_count < 12; ++i) {
        lua_rawgeti(L, 1, i);
        const char *s = luaL_checkstring(L, -1);
        snprintf(act.build_types[act.build_count++], 24, "%s", s);
        lua_pop(L, 1);
    }
    if (lua_isfunction(L, 2)) {
        lua_pushvalue(L, 2);
        act.fn_ref = luaL_ref(L, LUA_REGISTRYINDEX);
    }
    actor_enqueue(&w->actors[aid], act);
    capi_transcript_logf(w->tr, "t=%d factory=%d build count=%d", w->game_time, aid, act.build_count);
    return 0;
}

static int actor_m_start_repairs(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    ActorData *a = &w->actors[aid];
    a->health = a->max_health;
    capi_transcript_logf(w->tr, "t=%d actor=%d(%s) start_repairs", w->game_time, aid, a->type);
    return 0;
}

static int actor_m_target_paratroopers(lua_State *L) {
    World *w = get_world(L);
    int aid = (int)lua_tointeger(L, lua_upvalueindex(1));
    WPos *pos = (WPos *)luaL_checkudata(L, 1, MT_WPOS);
    int angle = (int)luaL_optinteger(L, 2, 0);
    int owner = w->actors[aid].owner_id;
    capi_transcript_logf(w->tr, "t=%d paradrop owner=%s pos=(%d,%d) angle=%d",
                         w->game_time, w->players[owner].name, pos->x, pos->y, angle);
    for (int i = 0; i < 3; ++i) {
        world_add_actor(w, "e1", owner, pos->x / 1024 + i, pos->y / 1024, 1, 0);
    }
    return 0;
}

static void push_actor_method(lua_State *L, int aid, lua_CFunction fn) {
    lua_pushinteger(L, aid);
    lua_pushcclosure(L, fn, 1);
}

static int actor_index(lua_State *L) {
    World *w = get_world(L);
    ActorProxy *ap = (ActorProxy *)luaL_checkudata(L, 1, MT_ACTOR);
    const char *k = luaL_checkstring(L, 2);
    ActorData *a = &w->actors[ap->actor_id];

    if (strcmp(k, "Location") == 0) { push_cpos(L, a->cx, a->cy); return 1; }
    if (strcmp(k, "CenterPosition") == 0) { push_wpos(L, a->wx, a->wy, a->wz); return 1; }
    if (strcmp(k, "Owner") == 0) { push_player(L, a->owner_id); return 1; }
    if (strcmp(k, "Facing") == 0) { lua_pushinteger(L, a->facing); return 1; }
    if (strcmp(k, "Type") == 0) { lua_pushstring(L, a->type); return 1; }
    if (strcmp(k, "IsDead") == 0) { lua_pushboolean(L, a->is_dead); return 1; }
    if (strcmp(k, "IsInWorld") == 0) { lua_pushboolean(L, a->is_in_world); return 1; }
    if (strcmp(k, "Health") == 0) { lua_pushinteger(L, a->health); return 1; }
    if (strcmp(k, "MaxHealth") == 0) { lua_pushinteger(L, a->max_health); return 1; }

    if (strcmp(k, "HasProperty") == 0) { push_actor_method(L, a->id, actor_m_has_property); return 1; }
    if (strcmp(k, "Move") == 0 || strcmp(k, "ScriptedMove") == 0) { push_actor_method(L, a->id, actor_m_move); return 1; }
    if (strcmp(k, "AttackMove") == 0) { push_actor_method(L, a->id, actor_m_attack_move); return 1; }
    if (strcmp(k, "Hunt") == 0) { push_actor_method(L, a->id, actor_m_hunt); return 1; }
    if (strcmp(k, "Attack") == 0) { push_actor_method(L, a->id, actor_m_attack); return 1; }
    if (strcmp(k, "ReturnToBase") == 0) { push_actor_method(L, a->id, actor_m_return_to_base); return 1; }
    if (strcmp(k, "CanTarget") == 0) { push_actor_method(L, a->id, actor_m_can_target); return 1; }
    if (strcmp(k, "Kill") == 0) { push_actor_method(L, a->id, actor_m_kill); return 1; }
    if (strcmp(k, "Panic") == 0) { push_actor_method(L, a->id, actor_m_panic); return 1; }
    if (strcmp(k, "LoadPassenger") == 0) { push_actor_method(L, a->id, actor_m_load_passenger); return 1; }
    if (strcmp(k, "UnloadPassenger") == 0) { push_actor_method(L, a->id, actor_m_unload_passenger); return 1; }
    if (strcmp(k, "MoveIntoWorld") == 0) { push_actor_method(L, a->id, actor_m_move_into_world); return 1; }
    if (strcmp(k, "CallFunc") == 0) { push_actor_method(L, a->id, actor_m_call_func); return 1; }
    if (strcmp(k, "Wait") == 0) { push_actor_method(L, a->id, actor_m_wait); return 1; }
    if (strcmp(k, "Destroy") == 0) { push_actor_method(L, a->id, actor_m_destroy); return 1; }
    if (strcmp(k, "Build") == 0) { push_actor_method(L, a->id, actor_m_build); return 1; }
    if (strcmp(k, "StartBuildingRepairs") == 0) { push_actor_method(L, a->id, actor_m_start_repairs); return 1; }
    if (strcmp(k, "TargetParatroopers") == 0) { push_actor_method(L, a->id, actor_m_target_paratroopers); return 1; }

    return luaL_error(L, "Actor has no property '%s'", k);
}

static int actor_newindex(lua_State *L) {
    World *w = get_world(L);
    ActorProxy *ap = (ActorProxy *)luaL_checkudata(L, 1, MT_ACTOR);
    const char *k = luaL_checkstring(L, 2);
    ActorData *a = &w->actors[ap->actor_id];
    if (strcmp(k, "IsInWorld") == 0) {
        a->is_in_world = lua_toboolean(L, 3);
        return 0;
    }
    return luaL_error(L, "Actor property '%s' is read-only", k);
}

static int actor_eq(lua_State *L) {
    ActorProxy *a = (ActorProxy *)luaL_checkudata(L, 1, MT_ACTOR);
    ActorProxy *b = (ActorProxy *)luaL_checkudata(L, 2, MT_ACTOR);
    lua_pushboolean(L, a->actor_id == b->actor_id);
    return 1;
}

static int actor_tostring(lua_State *L) {
    World *w = get_world(L);
    ActorProxy *a = (ActorProxy *)luaL_checkudata(L, 1, MT_ACTOR);
    lua_pushfstring(L, "Actor#%d(%s)", a->actor_id, w->actors[a->actor_id].type);
    return 1;
}

/* -------------------------------------------------------------------------
 * Player methods
 * ------------------------------------------------------------------------- */

static void check_player_win_loss(lua_State *L, World *w, int pid) {
    PlayerData *p = &w->players[pid];
    if (p->won || p->lost) {
        return;
    }
    int has_req = 0;
    int all_req_done = 1;
    int any_req_failed = 0;
    for (int i = 0; i < p->num_objs; ++i) {
        if (p->objs[i].required) {
            has_req = 1;
            if (!p->objs[i].completed) all_req_done = 0;
            if (p->objs[i].failed) any_req_failed = 1;
        }
    }
    if (!has_req) return;
    if (any_req_failed) {
        p->lost = 1;
        capi_transcript_logf(w->tr, "t=%d player_lost player=%s", w->game_time, p->name);
        for (int i = 0; i < w->num_triggers; ++i) {
            TriggerEntry *t = &w->triggers[i];
            if (t->active && t->kind == TRIG_ON_PLAYER_LOST && t->target_id == pid) {
                t->active = 0;
                int ref = t->fn_ref;
                t->fn_ref = LUA_NOREF;
                push_player(L, pid);
                invoke_ref(L, ref, 1);
                luaL_unref(L, LUA_REGISTRYINDEX, ref);
            }
        }
    } else if (all_req_done) {
        p->won = 1;
        capi_transcript_logf(w->tr, "t=%d player_won player=%s", w->game_time, p->name);
        for (int i = 0; i < w->num_triggers; ++i) {
            TriggerEntry *t = &w->triggers[i];
            if (t->active && t->kind == TRIG_ON_PLAYER_WON && t->target_id == pid) {
                t->active = 0;
                int ref = t->fn_ref;
                t->fn_ref = LUA_NOREF;
                push_player(L, pid);
                invoke_ref(L, ref, 1);
                luaL_unref(L, LUA_REGISTRYINDEX, ref);
            }
        }
    }
}

static int player_m_add_objective(lua_State *L) {
    World *w = get_world(L);
    int pid = (int)lua_tointeger(L, lua_upvalueindex(1));
    const char *desc = luaL_checkstring(L, 1);
    const char *kind = luaL_optstring(L, 2, "primary");
    int required = lua_isnone(L, 3) ? 1 : lua_toboolean(L, 3);
    PlayerData *p = &w->players[pid];
    CAPI_CHECK(p->num_objs < MAX_OBJS);
    int oid = p->num_objs++;
    Objective *o = &p->objs[oid];
    o->id = oid;
    snprintf(o->desc, sizeof(o->desc), "%s", desc);
    snprintf(o->kind, sizeof(o->kind), "%s", kind);
    o->required = required;
    o->completed = 0;
    o->failed = 0;
    capi_transcript_logf(w->tr, "t=%d add_obj player=%s id=%d req=%d desc=%s",
                         w->game_time, p->name, oid, required, desc);
    lua_pushinteger(L, oid);
    return 1;
}

static int player_m_mark_completed(lua_State *L) {
    World *w = get_world(L);
    int pid = (int)lua_tointeger(L, lua_upvalueindex(1));
    int oid = (int)luaL_checkinteger(L, 1);
    PlayerData *p = &w->players[pid];
    CAPI_CHECK(oid >= 0 && oid < p->num_objs);
    if (!p->objs[oid].completed && !p->objs[oid].failed) {
        p->objs[oid].completed = 1;
        capi_transcript_logf(w->tr, "t=%d obj_completed player=%s id=%d", w->game_time, p->name, oid);
        for (int i = 0; i < w->num_triggers; ++i) {
            TriggerEntry *t = &w->triggers[i];
            if (t->active && t->kind == TRIG_ON_OBJ_COMPLETED && t->target_id == pid) {
                push_player(L, pid);
                lua_pushinteger(L, oid);
                invoke_ref(L, t->fn_ref, 2);
            }
        }
        check_player_win_loss(L, w, pid);
    }
    return 0;
}

static int player_m_mark_failed(lua_State *L) {
    World *w = get_world(L);
    int pid = (int)lua_tointeger(L, lua_upvalueindex(1));
    int oid = (int)luaL_checkinteger(L, 1);
    PlayerData *p = &w->players[pid];
    CAPI_CHECK(oid >= 0 && oid < p->num_objs);
    if (!p->objs[oid].completed && !p->objs[oid].failed) {
        p->objs[oid].failed = 1;
        capi_transcript_logf(w->tr, "t=%d obj_failed player=%s id=%d", w->game_time, p->name, oid);
        for (int i = 0; i < w->num_triggers; ++i) {
            TriggerEntry *t = &w->triggers[i];
            if (t->active && t->kind == TRIG_ON_OBJ_FAILED && t->target_id == pid) {
                push_player(L, pid);
                lua_pushinteger(L, oid);
                invoke_ref(L, t->fn_ref, 2);
            }
        }
        check_player_win_loss(L, w, pid);
    }
    return 0;
}

static int player_m_is_obj_completed(lua_State *L) {
    World *w = get_world(L);
    int pid = (int)lua_tointeger(L, lua_upvalueindex(1));
    int oid = (int)luaL_checkinteger(L, 1);
    PlayerData *p = &w->players[pid];
    CAPI_CHECK(oid >= 0 && oid < p->num_objs);
    lua_pushboolean(L, p->objs[oid].completed);
    return 1;
}

static int player_m_get_obj_desc(lua_State *L) {
    World *w = get_world(L);
    int pid = (int)lua_tointeger(L, lua_upvalueindex(1));
    int oid = (int)luaL_checkinteger(L, 1);
    PlayerData *p = &w->players[pid];
    CAPI_CHECK(oid >= 0 && oid < p->num_objs);
    lua_pushstring(L, p->objs[oid].desc);
    return 1;
}

static int player_m_has_no_required_units(lua_State *L) {
    World *w = get_world(L);
    int pid = (int)lua_tointeger(L, lua_upvalueindex(1));
    int alive = 0;
    for (int i = 0; i < w->num_actors; ++i) {
        ActorData *a = &w->actors[i];
        if (a->owner_id == pid && !a->is_dead && a->is_in_world &&
            strcmp(a->type, "waypoint") != 0 && strcmp(a->type, "powerproxy.paratroopers") != 0 &&
            strcmp(a->type, "airstrike.proxy") != 0) {
            alive += 1;
        }
    }
    lua_pushboolean(L, alive == 0);
    return 1;
}

static int player_m_get_actors(lua_State *L) {
    World *w = get_world(L);
    int pid = (int)lua_tointeger(L, lua_upvalueindex(1));
    lua_newtable(L);
    int n = 0;
    for (int i = 0; i < w->num_actors; ++i) {
        ActorData *a = &w->actors[i];
        if (a->owner_id == pid && !a->is_dead && a->is_in_world && strcmp(a->type, "waypoint") != 0) {
            push_actor(L, a->id);
            lua_rawseti(L, -2, ++n);
        }
    }
    return 1;
}

static int player_m_get_actors_by_type(lua_State *L) {
    World *w = get_world(L);
    int pid = (int)lua_tointeger(L, lua_upvalueindex(1));
    const char *want = luaL_checkstring(L, 1);
    lua_newtable(L);
    int n = 0;
    for (int i = 0; i < w->num_actors; ++i) {
        ActorData *a = &w->actors[i];
        if (a->owner_id == pid && !a->is_dead && a->is_in_world && strcmp(a->type, want) == 0) {
            push_actor(L, a->id);
            lua_rawseti(L, -2, ++n);
        }
    }
    return 1;
}

static int player_m_get_ground_attackers(lua_State *L) {
    World *w = get_world(L);
    int pid = (int)lua_tointeger(L, lua_upvalueindex(1));
    lua_newtable(L);
    int n = 0;
    for (int i = 0; i < w->num_actors; ++i) {
        ActorData *a = &w->actors[i];
        if (a->owner_id == pid && !a->is_dead && a->is_in_world && a->can_hunt && strcmp(a->type, "yak") != 0) {
            push_actor(L, a->id);
            lua_rawseti(L, -2, ++n);
        }
    }
    return 1;
}

static void push_player_method(lua_State *L, int pid, lua_CFunction fn) {
    lua_pushinteger(L, pid);
    lua_pushcclosure(L, fn, 1);
}

static int player_index(lua_State *L) {
    World *w = get_world(L);
    PlayerProxy *pp = (PlayerProxy *)luaL_checkudata(L, 1, MT_PLAYER);
    const char *k = luaL_checkstring(L, 2);
    int pid = pp->player_id;

    if (strcmp(k, "InternalName") == 0) { lua_pushstring(L, w->players[pid].name); return 1; }
    if (strcmp(k, "AddObjective") == 0) { push_player_method(L, pid, player_m_add_objective); return 1; }
    if (strcmp(k, "MarkCompletedObjective") == 0) { push_player_method(L, pid, player_m_mark_completed); return 1; }
    if (strcmp(k, "MarkFailedObjective") == 0) { push_player_method(L, pid, player_m_mark_failed); return 1; }
    if (strcmp(k, "IsObjectiveCompleted") == 0) { push_player_method(L, pid, player_m_is_obj_completed); return 1; }
    if (strcmp(k, "GetObjectiveDescription") == 0) { push_player_method(L, pid, player_m_get_obj_desc); return 1; }
    if (strcmp(k, "HasNoRequiredUnits") == 0) { push_player_method(L, pid, player_m_has_no_required_units); return 1; }
    if (strcmp(k, "GetActors") == 0) { push_player_method(L, pid, player_m_get_actors); return 1; }
    if (strcmp(k, "GetActorsByType") == 0) { push_player_method(L, pid, player_m_get_actors_by_type); return 1; }
    if (strcmp(k, "GetGroundAttackers") == 0) { push_player_method(L, pid, player_m_get_ground_attackers); return 1; }
    return luaL_error(L, "Player has no property '%s'", k);
}

static int player_eq(lua_State *L) {
    PlayerProxy *a = (PlayerProxy *)luaL_checkudata(L, 1, MT_PLAYER);
    PlayerProxy *b = (PlayerProxy *)luaL_checkudata(L, 2, MT_PLAYER);
    lua_pushboolean(L, a->player_id == b->player_id);
    return 1;
}

static int player_tostring(lua_State *L) {
    World *w = get_world(L);
    PlayerProxy *p = (PlayerProxy *)luaL_checkudata(L, 1, MT_PLAYER);
    lua_pushfstring(L, "Player#%d(%s)", p->player_id, w->players[p->player_id].name);
    return 1;
}

/* -------------------------------------------------------------------------
 * Global OpenRA Libraries: Actor, Player, DateTime, Media, UserInterface,
 * Map, Reinforcements, Trigger, Utils
 * ------------------------------------------------------------------------- */

static int g_actor_create(lua_State *L) {
    World *w = get_world(L);
    const char *type = luaL_checkstring(L, 1);
    int add_to_world = lua_toboolean(L, 2);
    int owner_id = 0;
    int cx = 10, cy = 10;
    int has_wpos = 0;
    int wx = 0, wy = 0, wz = 0;
    int facing = 0;

    if (lua_istable(L, 3)) {
        lua_getfield(L, 3, "Owner");
        if (lua_isuserdata(L, -1)) {
            PlayerProxy *p = (PlayerProxy *)luaL_checkudata(L, -1, MT_PLAYER);
            owner_id = p->player_id;
        }
        lua_pop(L, 1);

        lua_getfield(L, 3, "Location");
        if (lua_isuserdata(L, -1)) {
            CPos *pos = (CPos *)luaL_checkudata(L, -1, MT_CPOS);
            cx = pos->x;
            cy = pos->y;
        }
        lua_pop(L, 1);

        lua_getfield(L, 3, "CenterPosition");
        if (lua_isuserdata(L, -1)) {
            WPos *wp = (WPos *)luaL_checkudata(L, -1, MT_WPOS);
            has_wpos = 1;
            wx = wp->x;
            wy = wp->y;
            wz = wp->z;
            cx = wx / 1024;
            cy = wy / 1024;
        }
        lua_pop(L, 1);

        lua_getfield(L, 3, "Facing");
        if (lua_isnumber(L, -1)) {
            facing = (int)lua_tointeger(L, -1);
        }
        lua_pop(L, 1);
    }

    int aid = world_add_actor(w, type, owner_id, cx, cy, add_to_world, 0);
    w->actors[aid].facing = facing;
    if (has_wpos) {
        w->actors[aid].wx = wx;
        w->actors[aid].wy = wy;
        w->actors[aid].wz = wz;
    }
    capi_transcript_logf(w->tr, "t=%d actor_create id=%d type=%s owner=%s in_world=%d pos=(%d,%d)",
                         w->game_time, aid, type, w->players[owner_id].name, add_to_world, cx, cy);
    push_actor(L, aid);
    return 1;
}

static int g_actor_cruise_altitude(lua_State *L) {
    const char *type = luaL_checkstring(L, 1);
    lua_pushinteger(L, strcmp(type, "yak") == 0 ? 2560 : 1536);
    return 1;
}

static int g_player_get_player(lua_State *L) {
    World *w = get_world(L);
    const char *name = luaL_checkstring(L, 1);
    int pid = world_find_player(w, name);
    push_player(L, pid);
    return 1;
}

static int datetime_seconds(lua_State *L) {
    lua_Number s = luaL_checknumber(L, 1);
    lua_pushinteger(L, (lua_Integer)(s * 25.0));
    return 1;
}

static int datetime_minutes(lua_State *L) {
    lua_Number m = luaL_checknumber(L, 1);
    lua_pushinteger(L, (lua_Integer)(m * 1500.0));
    return 1;
}

static int datetime_index(lua_State *L) {
    World *w = get_world(L);
    const char *k = luaL_checkstring(L, 2);
    if (strcmp(k, "GameTime") == 0) {
        lua_pushinteger(L, w->game_time);
        return 1;
    }
    lua_pushnil(L);
    return 1;
}

static int ui_get_fluent(lua_State *L) {
    const char *key = luaL_checkstring(L, 1);
    lua_pushfstring(L, "i18n:%s", key);
    return 1;
}

static int media_display(lua_State *L) {
    World *w = get_world(L);
    const char *text = luaL_checkstring(L, 1);
    const char *prefix = luaL_optstring(L, 2, "");
    capi_transcript_logf(w->tr, "t=%d media_msg prefix=%s text=%s", w->game_time, prefix, text);
    return 0;
}

static int media_display_player(lua_State *L) {
    World *w = get_world(L);
    PlayerProxy *p = (PlayerProxy *)luaL_checkudata(L, 1, MT_PLAYER);
    const char *text = luaL_checkstring(L, 2);
    const char *prefix = luaL_optstring(L, 3, "");
    capi_transcript_logf(w->tr, "t=%d media_msg_p player=%s prefix=%s text=%s",
                         w->game_time, w->players[p->player_id].name, prefix, text);
    return 0;
}

static int media_speech(lua_State *L) {
    World *w = get_world(L);
    PlayerProxy *p = (PlayerProxy *)luaL_checkudata(L, 1, MT_PLAYER);
    const char *notif = luaL_checkstring(L, 2);
    capi_transcript_logf(w->tr, "t=%d speech player=%s notif=%s",
                         w->game_time, w->players[p->player_id].name, notif);
    return 0;
}

static int map_lobby_opt(lua_State *L) {
    const char *k = luaL_checkstring(L, 1);
    const char *def = luaL_checkstring(L, 2);
    (void)k;
    lua_pushstring(L, def);
    return 1;
}

static int map_center_of_cell(lua_State *L) {
    CPos *c = (CPos *)luaL_checkudata(L, 1, MT_CPOS);
    push_wpos(L, c->x * 1024 + 512, c->y * 1024 + 512, 0);
    return 1;
}

static int map_actors_in_box(lua_State *L) {
    World *w = get_world(L);
    WPos *a = (WPos *)luaL_checkudata(L, 1, MT_WPOS);
    WPos *b = (WPos *)luaL_checkudata(L, 2, MT_WPOS);
    int has_pred = lua_isfunction(L, 3);
    int minx = a->x < b->x ? a->x : b->x;
    int maxx = a->x > b->x ? a->x : b->x;
    int miny = a->y < b->y ? a->y : b->y;
    int maxy = a->y > b->y ? a->y : b->y;

    lua_newtable(L);
    int n = 0;
    for (int i = 0; i < w->num_actors; ++i) {
        ActorData *act = &w->actors[i];
        if (act->is_dead || !act->is_in_world) continue;
        if (act->wx < minx || act->wx > maxx || act->wy < miny || act->wy > maxy) continue;
        if (has_pred) {
            lua_pushvalue(L, 3);
            push_actor(L, act->id);
            lua_call(L, 1, 1);
            int keep = lua_toboolean(L, -1);
            lua_pop(L, 1);
            if (!keep) continue;
        }
        push_actor(L, act->id);
        lua_rawseti(L, -2, ++n);
    }
    return 1;
}

static int map_actors_in_circle(lua_State *L) {
    World *w = get_world(L);
    WPos *center = (WPos *)luaL_checkudata(L, 1, MT_WPOS);
    WDist *rad = (WDist *)luaL_checkudata(L, 2, MT_WDIST);
    int has_pred = lua_isfunction(L, 3);
    int64_t r2 = (int64_t)rad->len * (int64_t)rad->len;

    lua_newtable(L);
    int n = 0;
    for (int i = 0; i < w->num_actors; ++i) {
        ActorData *act = &w->actors[i];
        if (act->is_dead || !act->is_in_world) continue;
        int64_t dx = (int64_t)act->wx - (int64_t)center->x;
        int64_t dy = (int64_t)act->wy - (int64_t)center->y;
        if (dx * dx + dy * dy > r2) continue;
        if (has_pred) {
            lua_pushvalue(L, 3);
            push_actor(L, act->id);
            lua_call(L, 1, 1);
            int keep = lua_toboolean(L, -1);
            lua_pop(L, 1);
            if (!keep) continue;
        }
        push_actor(L, act->id);
        lua_rawseti(L, -2, ++n);
    }
    return 1;
}

static int map_index(lua_State *L) {
    World *w = get_world(L);
    const char *k = luaL_checkstring(L, 2);
    if (strcmp(k, "NamedActors") == 0) {
        lua_newtable(L);
        int n = 0;
        for (int i = 0; i < w->num_actors; ++i) {
            if (w->actors[i].is_named && !w->actors[i].is_dead) {
                push_actor(L, w->actors[i].id);
                lua_rawseti(L, -2, ++n);
            }
        }
        return 1;
    }
    lua_pushnil(L);
    return 1;
}

static int reinforcements_reinforce(lua_State *L) {
    World *w = get_world(L);
    PlayerProxy *p = (PlayerProxy *)luaL_checkudata(L, 1, MT_PLAYER);
    luaL_checktype(L, 2, LUA_TTABLE);
    luaL_checktype(L, 3, LUA_TTABLE);
    int has_action = lua_isfunction(L, 5);

    int path_len = (int)lua_objlen(L, 3);
    CAPI_CHECK(path_len >= 1);
    lua_rawgeti(L, 3, 1);
    CPos *start = (CPos *)luaL_checkudata(L, -1, MT_CPOS);
    int sx = start->x, sy = start->y;
    lua_pop(L, 1);

    int n = (int)lua_objlen(L, 2);
    lua_newtable(L);
    for (int i = 1; i <= n; ++i) {
        lua_rawgeti(L, 2, i);
        const char *utype = luaL_checkstring(L, -1);
        int aid = world_add_actor(w, utype, p->player_id, sx, sy, 1, 0);
        capi_transcript_logf(w->tr, "t=%d reinforce id=%d type=%s owner=%s at=(%d,%d)",
                             w->game_time, aid, utype, w->players[p->player_id].name, sx, sy);
        lua_pop(L, 1);

        for (int j = 2; j <= path_len; ++j) {
            lua_rawgeti(L, 3, j);
            CPos *wp = (CPos *)luaL_checkudata(L, -1, MT_CPOS);
            ActorAction act;
            memset(&act, 0, sizeof(act));
            act.kind = ACT_MOVE;
            act.tx = wp->x;
            act.ty = wp->y;
            act.fn_ref = LUA_NOREF;
            actor_enqueue(&w->actors[aid], act);
            lua_pop(L, 1);
        }

        if (has_action) {
            lua_pushvalue(L, 5);
            push_actor(L, aid);
            lua_call(L, 1, 0);
        }

        push_actor(L, aid);
        lua_rawseti(L, -2, i);
    }
    return 1;
}

static int trigger_after_delay(lua_State *L) {
    World *w = get_world(L);
    int delay = (int)luaL_checkinteger(L, 1);
    luaL_checktype(L, 2, LUA_TFUNCTION);
    lua_pushvalue(L, 2);
    int ref = luaL_ref(L, LUA_REGISTRYINDEX);
    int tid = world_add_trigger(w, TRIG_DELAY, ref);
    w->triggers[tid].due_tick = w->game_time + (delay < 0 ? 0 : delay);
    return 0;
}

static int trigger_on_actor_event(lua_State *L, TriggerKind kind) {
    World *w = get_world(L);
    ActorProxy *a = (ActorProxy *)luaL_checkudata(L, 1, MT_ACTOR);
    luaL_checktype(L, 2, LUA_TFUNCTION);
    lua_pushvalue(L, 2);
    int ref = luaL_ref(L, LUA_REGISTRYINDEX);
    int tid = world_add_trigger(w, kind, ref);
    w->triggers[tid].target_id = a->actor_id;
    return 0;
}

static int trigger_on_idle(lua_State *L) { return trigger_on_actor_event(L, TRIG_ON_IDLE); }
static int trigger_on_killed(lua_State *L) { return trigger_on_actor_event(L, TRIG_ON_KILLED); }
static int trigger_on_damaged(lua_State *L) { return trigger_on_actor_event(L, TRIG_ON_DAMAGED); }
static int trigger_on_capture(lua_State *L) { return trigger_on_actor_event(L, TRIG_ON_CAPTURE); }

static int trigger_on_group_event(lua_State *L, TriggerKind kind) {
    World *w = get_world(L);
    luaL_checktype(L, 1, LUA_TTABLE);
    luaL_checktype(L, 2, LUA_TFUNCTION);
    lua_pushvalue(L, 2);
    int ref = luaL_ref(L, LUA_REGISTRYINDEX);
    int tid = world_add_trigger(w, kind, ref);
    TriggerEntry *t = &w->triggers[tid];
    int n = (int)lua_objlen(L, 1);
    for (int i = 1; i <= n && t->group_len < MAX_GROUP; ++i) {
        lua_rawgeti(L, 1, i);
        ActorProxy *a = (ActorProxy *)luaL_checkudata(L, -1, MT_ACTOR);
        t->group[t->group_len++] = a->actor_id;
        lua_pop(L, 1);
    }
    return 0;
}

static int trigger_on_all_killed(lua_State *L) { return trigger_on_group_event(L, TRIG_ON_ALL_KILLED); }
static int trigger_on_all_removed(lua_State *L) { return trigger_on_group_event(L, TRIG_ON_ALL_REMOVED); }

static int trigger_on_footprint(lua_State *L) {
    World *w = get_world(L);
    luaL_checktype(L, 1, LUA_TTABLE);
    luaL_checktype(L, 2, LUA_TFUNCTION);
    lua_rawgeti(L, 1, 1);
    CPos *c = (CPos *)luaL_checkudata(L, -1, MT_CPOS);
    int cx = c->x, cy = c->y;
    lua_pop(L, 1);
    lua_pushvalue(L, 2);
    int ref = luaL_ref(L, LUA_REGISTRYINDEX);
    int tid = world_add_trigger(w, TRIG_ON_FOOTPRINT, ref);
    w->triggers[tid].cell_x = cx;
    w->triggers[tid].cell_y = cy;
    lua_pushinteger(L, w->triggers[tid].id);
    return 1;
}

static int trigger_remove_footprint(lua_State *L) {
    World *w = get_world(L);
    int id = (int)luaL_checkinteger(L, 1);
    for (int i = 0; i < w->num_triggers; ++i) {
        if (w->triggers[i].id == id && w->triggers[i].active) {
            w->triggers[i].active = 0;
            if (w->triggers[i].fn_ref != LUA_NOREF) {
                luaL_unref(L, LUA_REGISTRYINDEX, w->triggers[i].fn_ref);
                w->triggers[i].fn_ref = LUA_NOREF;
            }
        }
    }
    return 0;
}

static int trigger_clear_all(lua_State *L) {
    World *w = get_world(L);
    ActorProxy *a = (ActorProxy *)luaL_checkudata(L, 1, MT_ACTOR);
    for (int i = 0; i < w->num_triggers; ++i) {
        if (w->triggers[i].active && w->triggers[i].target_id == a->actor_id &&
            (w->triggers[i].kind == TRIG_ON_IDLE || w->triggers[i].kind == TRIG_ON_KILLED ||
             w->triggers[i].kind == TRIG_ON_DAMAGED || w->triggers[i].kind == TRIG_ON_CAPTURE)) {
            w->triggers[i].active = 0;
            if (w->triggers[i].fn_ref != LUA_NOREF) {
                luaL_unref(L, LUA_REGISTRYINDEX, w->triggers[i].fn_ref);
                w->triggers[i].fn_ref = LUA_NOREF;
            }
        }
    }
    return 0;
}

static int trigger_on_player_event(lua_State *L, TriggerKind kind) {
    World *w = get_world(L);
    PlayerProxy *p = (PlayerProxy *)luaL_checkudata(L, 1, MT_PLAYER);
    luaL_checktype(L, 2, LUA_TFUNCTION);
    lua_pushvalue(L, 2);
    int ref = luaL_ref(L, LUA_REGISTRYINDEX);
    int tid = world_add_trigger(w, kind, ref);
    w->triggers[tid].target_id = p->player_id;
    return 0;
}

static int trigger_on_obj_completed(lua_State *L) { return trigger_on_player_event(L, TRIG_ON_OBJ_COMPLETED); }
static int trigger_on_obj_failed(lua_State *L) { return trigger_on_player_event(L, TRIG_ON_OBJ_FAILED); }
static int trigger_on_player_won(lua_State *L) { return trigger_on_player_event(L, TRIG_ON_PLAYER_WON); }
static int trigger_on_player_lost(lua_State *L) { return trigger_on_player_event(L, TRIG_ON_PLAYER_LOST); }

/* OpenRA Utils.* implemented via C API */
static int utils_do(lua_State *L) {
    luaL_checktype(L, 1, LUA_TTABLE);
    luaL_checktype(L, 2, LUA_TFUNCTION);
    int n = (int)lua_objlen(L, 1);
    for (int i = 1; i <= n; ++i) {
        lua_pushvalue(L, 2);
        lua_rawgeti(L, 1, i);
        lua_call(L, 1, 0);
    }
    return 0;
}

static int utils_where(lua_State *L) {
    luaL_checktype(L, 1, LUA_TTABLE);
    luaL_checktype(L, 2, LUA_TFUNCTION);
    lua_newtable(L);
    int n = (int)lua_objlen(L, 1);
    int out = 0;
    for (int i = 1; i <= n; ++i) {
        lua_pushvalue(L, 2);
        lua_rawgeti(L, 1, i);
        lua_call(L, 1, 1);
        int keep = lua_toboolean(L, -1);
        lua_pop(L, 1);
        if (keep) {
            lua_rawgeti(L, 1, i);
            lua_rawseti(L, -2, ++out);
        }
    }
    return 1;
}

static int utils_any(lua_State *L) {
    luaL_checktype(L, 1, LUA_TTABLE);
    luaL_checktype(L, 2, LUA_TFUNCTION);
    int n = (int)lua_objlen(L, 1);
    for (int i = 1; i <= n; ++i) {
        lua_pushvalue(L, 2);
        lua_rawgeti(L, 1, i);
        lua_call(L, 1, 1);
        int ok = lua_toboolean(L, -1);
        lua_pop(L, 1);
        if (ok) {
            lua_pushboolean(L, 1);
            return 1;
        }
    }
    lua_pushboolean(L, 0);
    return 1;
}

static int utils_skip(lua_State *L) {
    luaL_checktype(L, 1, LUA_TTABLE);
    int count = (int)luaL_checkinteger(L, 2);
    int n = (int)lua_objlen(L, 1);
    lua_newtable(L);
    int out = 0;
    for (int i = count + 1; i <= n; ++i) {
        lua_rawgeti(L, 1, i);
        lua_rawseti(L, -2, ++out);
    }
    return 1;
}

static int utils_random(lua_State *L) {
    World *w = get_world(L);
    luaL_checktype(L, 1, LUA_TTABLE);
    int n = (int)lua_objlen(L, 1);
    if (n <= 0) {
        lua_pushnil(L);
        return 1;
    }
    int idx = (int)(capi_rng_next(&w->rng) % (uint64_t)n) + 1;
    lua_rawgeti(L, 1, idx);
    return 1;
}

/* -------------------------------------------------------------------------
 * Host registration & Simulation loop
 * ------------------------------------------------------------------------- */

static void register_openra_api(lua_State *L, World *w) {
    lua_pushlightuserdata(L, &g_world_reg_key);
    lua_pushlightuserdata(L, w);
    lua_rawset(L, LUA_REGISTRYINDEX);

    /* Metatables */
    luaL_newmetatable(L, MT_CPOS);
    lua_pushcfunction(L, cpos_add);      lua_setfield(L, -2, "__add");
    lua_pushcfunction(L, cpos_sub);      lua_setfield(L, -2, "__sub");
    lua_pushcfunction(L, cpos_eq);       lua_setfield(L, -2, "__eq");
    lua_pushcfunction(L, cpos_index);    lua_setfield(L, -2, "__index");
    lua_pushcfunction(L, cpos_tostring); lua_setfield(L, -2, "__tostring");
    lua_pushcfunction(L, udata_gc);      lua_setfield(L, -2, "__gc");
    lua_pop(L, 1);

    luaL_newmetatable(L, MT_CVEC);
    lua_pushcfunction(L, cvec_eq);       lua_setfield(L, -2, "__eq");
    lua_pushcfunction(L, cvec_tostring); lua_setfield(L, -2, "__tostring");
    lua_pushcfunction(L, udata_gc);      lua_setfield(L, -2, "__gc");
    lua_pop(L, 1);

    luaL_newmetatable(L, MT_WPOS);
    lua_pushcfunction(L, wpos_add);      lua_setfield(L, -2, "__add");
    lua_pushcfunction(L, wpos_sub);      lua_setfield(L, -2, "__sub");
    lua_pushcfunction(L, wpos_eq);       lua_setfield(L, -2, "__eq");
    lua_pushcfunction(L, wpos_tostring); lua_setfield(L, -2, "__tostring");
    lua_pushcfunction(L, udata_gc);      lua_setfield(L, -2, "__gc");
    lua_pop(L, 1);

    luaL_newmetatable(L, MT_WVEC);
    lua_pushcfunction(L, wvec_index);    lua_setfield(L, -2, "__index");
    lua_pushcfunction(L, wvec_tostring); lua_setfield(L, -2, "__tostring");
    lua_pushcfunction(L, udata_gc);      lua_setfield(L, -2, "__gc");
    lua_pop(L, 1);

    luaL_newmetatable(L, MT_WDIST);
    lua_pushcfunction(L, udata_gc);      lua_setfield(L, -2, "__gc");
    lua_pop(L, 1);

    luaL_newmetatable(L, MT_ACTOR);
    lua_pushcfunction(L, actor_index);    lua_setfield(L, -2, "__index");
    lua_pushcfunction(L, actor_newindex); lua_setfield(L, -2, "__newindex");
    lua_pushcfunction(L, actor_eq);       lua_setfield(L, -2, "__eq");
    lua_pushcfunction(L, actor_tostring); lua_setfield(L, -2, "__tostring");
    lua_pushcfunction(L, udata_gc);       lua_setfield(L, -2, "__gc");
    lua_pop(L, 1);

    luaL_newmetatable(L, MT_PLAYER);
    lua_pushcfunction(L, player_index);    lua_setfield(L, -2, "__index");
    lua_pushcfunction(L, player_eq);       lua_setfield(L, -2, "__eq");
    lua_pushcfunction(L, player_tostring); lua_setfield(L, -2, "__tostring");
    lua_pushcfunction(L, udata_gc);        lua_setfield(L, -2, "__gc");
    lua_pop(L, 1);

    static const luaL_Reg cvec_lib[] = {{"New", cvec_new}, {NULL, NULL}};
    luaL_register(L, "CVec", cvec_lib); lua_pop(L, 1);

    static const luaL_Reg wvec_lib[] = {{"New", wvec_new}, {NULL, NULL}};
    luaL_register(L, "WVec", wvec_lib); lua_pop(L, 1);

    static const luaL_Reg wdist_lib[] = {{"New", wdist_new}, {NULL, NULL}};
    luaL_register(L, "WDist", wdist_lib); lua_pop(L, 1);

    static const luaL_Reg actor_lib[] = {
        {"Create", g_actor_create},
        {"CruiseAltitude", g_actor_cruise_altitude},
        {NULL, NULL}
    };
    luaL_register(L, "Actor", actor_lib); lua_pop(L, 1);

    static const luaL_Reg player_lib[] = {{"GetPlayer", g_player_get_player}, {NULL, NULL}};
    luaL_register(L, "Player", player_lib); lua_pop(L, 1);

    static const luaL_Reg dt_lib[] = {
        {"Seconds", datetime_seconds},
        {"Minutes", datetime_minutes},
        {NULL, NULL}
    };
    luaL_register(L, "DateTime", dt_lib);
    lua_newtable(L);
    lua_pushcfunction(L, datetime_index);
    lua_setfield(L, -2, "__index");
    lua_setmetatable(L, -2);
    lua_pop(L, 1);

    lua_newtable(L);
    lua_pushinteger(L, 0);   lua_setfield(L, -2, "North");
    lua_pushinteger(L, 256); lua_setfield(L, -2, "East");
    lua_pushinteger(L, 512); lua_setfield(L, -2, "South");
    lua_pushinteger(L, 768); lua_setfield(L, -2, "West");
    lua_setglobal(L, "Angle");

    lua_newtable(L);
    lua_setglobal(L, "Camera");

    static const luaL_Reg ui_lib[] = {{"GetFluentMessage", ui_get_fluent}, {NULL, NULL}};
    luaL_register(L, "UserInterface", ui_lib); lua_pop(L, 1);

    static const luaL_Reg media_lib[] = {
        {"DisplayMessage", media_display},
        {"DisplayMessageToPlayer", media_display_player},
        {"PlaySpeechNotification", media_speech},
        {"PlaySoundNotification", media_speech},
        {NULL, NULL}
    };
    luaL_register(L, "Media", media_lib); lua_pop(L, 1);

    static const luaL_Reg map_lib[] = {
        {"LobbyOptionOrDefault", map_lobby_opt},
        {"CenterOfCell", map_center_of_cell},
        {"ActorsInBox", map_actors_in_box},
        {"ActorsInCircle", map_actors_in_circle},
        {NULL, NULL}
    };
    luaL_register(L, "Map", map_lib);
    lua_newtable(L);
    lua_pushcfunction(L, map_index);
    lua_setfield(L, -2, "__index");
    lua_setmetatable(L, -2);
    lua_pop(L, 1);

    static const luaL_Reg reinf_lib[] = {{"Reinforce", reinforcements_reinforce}, {NULL, NULL}};
    luaL_register(L, "Reinforcements", reinf_lib); lua_pop(L, 1);

    static const luaL_Reg trig_lib[] = {
        {"AfterDelay", trigger_after_delay},
        {"OnIdle", trigger_on_idle},
        {"OnKilled", trigger_on_killed},
        {"OnAllKilled", trigger_on_all_killed},
        {"OnAllRemovedFromWorld", trigger_on_all_removed},
        {"OnDamaged", trigger_on_damaged},
        {"OnCapture", trigger_on_capture},
        {"OnEnteredFootprint", trigger_on_footprint},
        {"RemoveFootprintTrigger", trigger_remove_footprint},
        {"ClearAll", trigger_clear_all},
        {"OnObjectiveCompleted", trigger_on_obj_completed},
        {"OnObjectiveFailed", trigger_on_obj_failed},
        {"OnPlayerWon", trigger_on_player_won},
        {"OnPlayerLost", trigger_on_player_lost},
        {NULL, NULL}
    };
    luaL_register(L, "Trigger", trig_lib); lua_pop(L, 1);

    static const luaL_Reg utils_lib[] = {
        {"Do", utils_do},
        {"Where", utils_where},
        {"Any", utils_any},
        {"Skip", utils_skip},
        {"Random", utils_random},
        {NULL, NULL}
    };
    luaL_register(L, "Utils", utils_lib); lua_pop(L, 1);
}

static void step_world_tick(lua_State *L, World *w) {
    w->game_time += 1;

    /* 1. Fire due AfterDelay triggers */
    for (int i = 0; i < w->num_triggers; ++i) {
        TriggerEntry *t = &w->triggers[i];
        if (t->active && t->kind == TRIG_DELAY && t->due_tick <= w->game_time) {
            t->active = 0;
            int ref = t->fn_ref;
            t->fn_ref = LUA_NOREF;
            invoke_ref(L, ref, 0);
            luaL_unref(L, LUA_REGISTRYINDEX, ref);
        }
    }

    /* 2. Step actor action queues (1 step per tick) */
    for (int i = 0; i < w->num_actors; ++i) {
        ActorData *a = &w->actors[i];
        if (a->is_dead) continue;
        if (a->q_head < a->q_tail) {
            ActorAction *act = &a->queue[a->q_head];
            switch (act->kind) {
                case ACT_MOVE:
                case ACT_ATTACK_MOVE:
                    a->cx = act->tx;
                    a->cy = act->ty;
                    a->wx = a->cx * 1024 + 512;
                    a->wy = a->cy * 1024 + 512;
                    a->q_head += 1;
                    fire_footprint_triggers(L, w, a->id);
                    break;
                case ACT_CALL_FUNC: {
                    int ref = act->fn_ref;
                    act->fn_ref = LUA_NOREF;
                    a->q_head += 1;
                    if (ref != LUA_NOREF) {
                        invoke_ref(L, ref, 0);
                        luaL_unref(L, LUA_REGISTRYINDEX, ref);
                    }
                    break;
                }
                case ACT_WAIT:
                    if (act->wait_ticks > 1) {
                        act->wait_ticks -= 1;
                    } else {
                        a->q_head += 1;
                    }
                    break;
                case ACT_DESTROY:
                    a->q_head += 1;
                    a->is_in_world = 0;
                    a->is_dead = 1;
                    capi_transcript_logf(w->tr, "t=%d actor_destroyed id=%d(%s)", w->game_time, a->id, a->type);
                    break;
                case ACT_BUILD:
                    if (act->wait_ticks > 1) {
                        act->wait_ticks -= 1;
                    } else {
                        int ref = act->fn_ref;
                        int bcnt = act->build_count;
                        char types[12][24];
                        memcpy(types, act->build_types, sizeof(types));
                        act->fn_ref = LUA_NOREF;
                        a->q_head += 1;
                        lua_newtable(L);
                        for (int k = 0; k < bcnt; ++k) {
                            int uid = world_add_actor(w, types[k], a->owner_id, a->cx + 1, a->cy, 1, 0);
                            push_actor(L, uid);
                            lua_rawseti(L, -2, k + 1);
                        }
                        if (ref != LUA_NOREF) {
                            invoke_ref(L, ref, 1);
                            luaL_unref(L, LUA_REGISTRYINDEX, ref);
                        } else {
                            lua_pop(L, 1);
                        }
                    }
                    break;
            }
        } else if (a->is_in_world && !a->idle_fired) {
            a->idle_fired = 1;
            for (int t = 0; t < w->num_triggers; ++t) {
                TriggerEntry *tr = &w->triggers[t];
                if (tr->active && tr->kind == TRIG_ON_IDLE && tr->target_id == a->id) {
                    push_actor(L, a->id);
                    invoke_ref(L, tr->fn_ref, 1);
                }
            }
        }
    }

    /* 3. Invoke mission Tick() */
    lua_getglobal(L, "Tick");
    if (lua_isfunction(L, -1)) {
        if (lua_pcall(L, 0, 0, 0) != LUA_OK) {
            fprintf(stderr, "FATAL: Tick() failed at t=%d: %s\n", w->game_time, lua_tostring(L, -1));
            exit(1);
        }
    } else {
        lua_pop(L, 1);
    }

    if (w->gc_stress && (w->game_time % 50 == 0)) {
        lua_gc(L, LUA_GCCOLLECT, 0);
    }
}

static void cleanup_world_refs(lua_State *L, World *w) {
    for (int i = 0; i < w->num_triggers; ++i) {
        if (w->triggers[i].fn_ref != LUA_NOREF) {
            luaL_unref(L, LUA_REGISTRYINDEX, w->triggers[i].fn_ref);
            w->triggers[i].fn_ref = LUA_NOREF;
        }
    }
    for (int i = 0; i < w->num_actors; ++i) {
        for (int q = w->actors[i].q_head; q < w->actors[i].q_tail; ++q) {
            if (w->actors[i].queue[q].fn_ref != LUA_NOREF) {
                luaL_unref(L, LUA_REGISTRYINDEX, w->actors[i].queue[q].fn_ref);
                w->actors[i].queue[q].fn_ref = LUA_NOREF;
            }
        }
    }
}

static int add_named_actor(lua_State *L, World *w, const char *global_name,
                           const char *type, int owner_id, int cx, int cy) {
    int id = world_add_actor(w, type, owner_id, cx, cy, 1, 1);
    push_actor(L, id);
    lua_setglobal(L, global_name);
    return id;
}

typedef struct MissionStats {
    uint64_t fuel;
    uint64_t udata_created;
    uint64_t udata_finalized;
} MissionStats;

static MissionStats run_mission(
    const char *suite_dir,
    const char *mission_name,
    const char *campaign_rel,
    const char *mission_rel,
    capi_run_mode mode,
    capi_transcript *tr
) {
    World *w = (World *)calloc(1, sizeof(World));
    CAPI_CHECK(w != NULL);
    w->tr = tr;
    w->rng = 0x4f50454e52410001ULL;
    w->gc_stress = (mode == CAPI_MODE_GC_STRESS);

    capi_transcript_logf(tr, "=== MISSION %s ===", mission_name);

    lua_State *L = capi_create_state(mode, 0x4f50454e5241ULL, 1ULL << 30, 1ULL << 32, 32u * 1024u * 1024u, 1);
    register_openra_api(L, w);

    int neutral = world_add_player(w, "Neutral");
    int gdi = -1, nod = -1, ussr = -1, france = -1, germany = -1, villagers = -1;

    /* Mission-specific map actors & waypoints */
    int nod_refinery = -1;
    int rush[4] = {-1, -1, -1, -1};
    int sams[4] = {-1, -1, -1, -1};
    int nikoomba = -1;
    int hay_house = -1, church = -1, para_hut = -1, pill1 = -1, pill2 = -1, start_jeep = -1;
    int airfields[3] = {-1, -1, -1};

    if (strcmp(mission_name, "gdi01") == 0) {
        gdi = world_add_player(w, "GDI");
        nod = world_add_player(w, "Nod");
        add_named_actor(L, w, "lstStart", "waypoint", neutral, 20, 45);
        add_named_actor(L, w, "lstEnd", "waypoint", neutral, 20, 38);
        add_named_actor(L, w, "reinforcementsTarget", "waypoint", neutral, 22, 34);
        add_named_actor(L, w, "mcvTarget", "waypoint", neutral, 24, 34);
        add_named_actor(L, w, "nod0", "waypoint", neutral, 30, 10);
        add_named_actor(L, w, "nod1", "waypoint", neutral, 28, 16);
        add_named_actor(L, w, "nod2", "waypoint", neutral, 26, 22);
        add_named_actor(L, w, "nod3", "waypoint", neutral, 24, 28);
        world_add_actor(w, "e1", nod, 30, 12, 1, 0);
    } else if (strcmp(mission_name, "gdi02") == 0) {
        gdi = world_add_player(w, "GDI");
        nod = world_add_player(w, "Nod");
        add_named_actor(L, w, "lstStart", "waypoint", neutral, 10, 40);
        add_named_actor(L, w, "lstEnd", "waypoint", neutral, 10, 34);
        add_named_actor(L, w, "NodAttackWaypoint", "waypoint", neutral, 16, 28);
        rush[0] = add_named_actor(L, w, "RushBuggy", "bggy", nod, 14, 30);
        rush[1] = add_named_actor(L, w, "RushRifle1", "e1", nod, 15, 30);
        rush[2] = add_named_actor(L, w, "RushRifle2", "e1", nod, 16, 30);
        rush[3] = add_named_actor(L, w, "RushRifle3", "e1", nod, 17, 30);
        nod_refinery = add_named_actor(L, w, "NodRefinery", "proc", nod, 28, 12);
        world_add_actor(w, "e1", gdi, 12, 33, 1, 0);
        for (int i = 0; i < 8; ++i) {
            world_add_actor(w, "e1", nod, 26 + (i % 3), 14 + (i / 3), 1, 0);
        }
    } else if (strcmp(mission_name, "gdi03") == 0) {
        gdi = world_add_player(w, "GDI");
        nod = world_add_player(w, "Nod");
        add_named_actor(L, w, "VehicleStart", "waypoint", neutral, 5, 40);
        add_named_actor(L, w, "VehicleStop", "waypoint", neutral, 10, 36);
        add_named_actor(L, w, "InfantryStart", "waypoint", neutral, 6, 40);
        add_named_actor(L, w, "InfantryStop", "waypoint", neutral, 12, 36);
        add_named_actor(L, w, "MCVwaypoint", "waypoint", neutral, 14, 35);
        add_named_actor(L, w, "AttackWaypoint", "waypoint", neutral, 15, 34);
        add_named_actor(L, w, "AttackRallypoint1", "waypoint", neutral, 20, 26);
        add_named_actor(L, w, "AttackRallypoint2", "waypoint", neutral, 18, 30);
        add_named_actor(L, w, "NodBarracks", "hand", nod, 28, 14);
        sams[0] = add_named_actor(L, w, "Sam1", "sam", nod, 20, 18);
        sams[1] = add_named_actor(L, w, "Sam2", "sam", nod, 24, 18);
        sams[2] = add_named_actor(L, w, "Sam3", "sam", nod, 28, 18);
        sams[3] = add_named_actor(L, w, "Sam4", "sam", nod, 32, 18);
        add_named_actor(L, w, "Sam4Guard0", "e1", nod, 31, 19);
        add_named_actor(L, w, "Sam4Guard1", "e1", nod, 32, 19);
        add_named_actor(L, w, "Sam4Guard2", "e1", nod, 33, 19);
        add_named_actor(L, w, "Sam4Guard3", "e1", nod, 31, 20);
        add_named_actor(L, w, "Sam4Guard4", "e1", nod, 32, 20);
        add_named_actor(L, w, "HiddenBuggy", "bggy", nod, 33, 20);
    } else if (strcmp(mission_name, "nod01") == 0) {
        nod = world_add_player(w, "Nod");
        gdi = world_add_player(w, "GDI");
        villagers = world_add_player(w, "Villagers");
        add_named_actor(L, w, "StartSpawnPointLeft", "waypoint", neutral, 8, 42);
        add_named_actor(L, w, "StartSpawnPointRight", "waypoint", neutral, 14, 42);
        add_named_actor(L, w, "StartRallyPoint", "waypoint", neutral, 11, 36);
        add_named_actor(L, w, "VillageSpawnPoint", "waypoint", neutral, 24, 30);
        add_named_actor(L, w, "VillageRallyPoint", "waypoint", neutral, 24, 24);
        nikoomba = add_named_actor(L, w, "Nikoomba", "chan", gdi, 26, 16);
        world_add_actor(w, "e1", gdi, 20, 24, 1, 0);
        world_add_actor(w, "v01", villagers, 24, 20, 1, 0);
    } else if (strcmp(mission_name, "soviet01") == 0) {
        ussr = world_add_player(w, "USSR");
        france = world_add_player(w, "France");
        germany = world_add_player(w, "Germany");
        add_named_actor(L, w, "YakEntry", "waypoint", neutral, 2, 10);
        airfields[0] = add_named_actor(L, w, "Airfield1", "afld", ussr, 30, 30);
        airfields[1] = add_named_actor(L, w, "Airfield2", "afld", ussr, 33, 30);
        airfields[2] = add_named_actor(L, w, "Airfield3", "afld", ussr, 36, 30);
        start_jeep = add_named_actor(L, w, "StartJeep", "jeep", france, 14, 18);
        add_named_actor(L, w, "StartJeepMovePoint", "waypoint", neutral, 18, 18);
        add_named_actor(L, w, "BridgeWaypoint", "waypoint", neutral, 14, 14);
        add_named_actor(L, w, "BridgeBarrel", "v19", france, 18, 19);
        world_add_actor(w, "bridge1", france, 20, 20, 1, 0);
        church = add_named_actor(L, w, "Church", "v01", germany, 22, 16);
        para_hut = add_named_actor(L, w, "ParaHut", "v01", france, 24, 16);
        hay_house = add_named_actor(L, w, "HayHouse", "v01", france, 20, 16);
        add_named_actor(L, w, "CivSpawn", "waypoint", neutral, 20, 17);
        pill1 = add_named_actor(L, w, "PillboxBarrel1", "v19", germany, 26, 18);
        add_named_actor(L, w, "Pillbox1", "pbox", germany, 26, 19);
        pill2 = add_named_actor(L, w, "PillboxBarrel2", "v19", germany, 28, 18);
        add_named_actor(L, w, "Pillbox2", "pbox", germany, 28, 19);
    }

    char path[1024];
    capi_join_path(path, sizeof(path), suite_dir, "mods/common/scripts/utils.lua");
    capi_load_and_run_file(L, path);
    capi_join_path(path, sizeof(path), suite_dir, campaign_rel);
    capi_load_and_run_file(L, path);
    capi_join_path(path, sizeof(path), suite_dir, mission_rel);
    capi_load_and_run_file(L, path);

    lua_getglobal(L, "WorldLoaded");
    CAPI_CHECK(lua_isfunction(L, -1));
    if (lua_pcall(L, 0, 0, 0) != LUA_OK) {
        fprintf(stderr, "FATAL: WorldLoaded() failed for %s: %s\n", mission_name, lua_tostring(L, -1));
        exit(1);
    }

    /* Simulate 1800 ticks (72 in-game seconds) with deterministic mission events */
    for (int t = 1; t <= 1800; ++t) {
        step_world_tick(L, w);

        if (strcmp(mission_name, "gdi01") == 0) {
            if (t == 400) {
                world_add_actor(w, "fact", gdi, 24, 34, 1, 0);
                world_add_actor(w, "nuke", gdi, 26, 34, 1, 0);
                world_add_actor(w, "pyle", gdi, 28, 34, 1, 0);
            }
            if (t == 1650) {
                for (int i = 0; i < w->num_actors; ++i) {
                    if (w->actors[i].owner_id == nod && !w->actors[i].is_dead) {
                        kill_actor(L, w, i);
                    }
                }
            }
        } else if (strcmp(mission_name, "gdi02") == 0) {
            if (t == 100) {
                for (int k = 0; k < 4; ++k) kill_actor(L, w, rush[k]);
            }
            if (t == 600) {
                capture_actor(L, w, nod_refinery, gdi);
            }
            if (t == 900) {
                /* Kill current attacker wave to trigger recursive NodAttack */
                int killed = 0;
                for (int i = 0; i < w->num_actors && killed < 4; ++i) {
                    if (w->actors[i].owner_id == nod && !w->actors[i].is_dead && w->actors[i].can_hunt) {
                        kill_actor(L, w, i);
                        killed++;
                    }
                }
            }
            if (t == 1600) {
                for (int i = 0; i < w->num_actors; ++i) {
                    if (w->actors[i].owner_id == nod && !w->actors[i].is_dead) {
                        kill_actor(L, w, i);
                    }
                }
            }
        } else if (strcmp(mission_name, "gdi03") == 0) {
            if (t == 250) {
                damage_actor(L, w, sams[3], 0, 350);
            }
            if (t == 500) {
                /* Also exercise GetAirstrikeTarget from cnc/scripts/campaign.lua! */
                lua_getglobal(L, "GetAirstrikeTarget");
                push_player(L, nod);
                if (lua_pcall(L, 1, 1, 0) != LUA_OK) {
                    fprintf(stderr, "FATAL: GetAirstrikeTarget failed: %s\n", lua_tostring(L, -1));
                    exit(1);
                }
                capi_transcript_logf(tr, "t=%d airstrike_target_is_udata=%d", w->game_time, lua_isuserdata(L, -1));
                lua_pop(L, 1);
            }
            if (t == 700) {
                for (int k = 0; k < 4; ++k) kill_actor(L, w, sams[k]);
            }
            if (t == 1600) {
                for (int i = 0; i < w->num_actors; ++i) {
                    if (w->actors[i].owner_id == nod && !w->actors[i].is_dead) {
                        kill_actor(L, w, i);
                    }
                }
            }
        } else if (strcmp(mission_name, "nod01") == 0) {
            if (t == 500) {
                kill_actor(L, w, nikoomba);
            }
            if (t == 1600) {
                for (int i = 0; i < w->num_actors; ++i) {
                    if ((w->actors[i].owner_id == gdi || w->actors[i].owner_id == villagers) &&
                        !w->actors[i].is_dead) {
                        kill_actor(L, w, i);
                    }
                }
            }
        } else if (strcmp(mission_name, "soviet01") == 0) {
            if (t == 120) {
                /* Exercise InitializeAttackAircraft from ra/scripts/campaign.lua! */
                for (int i = 0; i < w->num_actors; ++i) {
                    if (strcmp(w->actors[i].type, "yak") == 0 && !w->actors[i].is_dead) {
                        lua_getglobal(L, "InitializeAttackAircraft");
                        push_actor(L, i);
                        push_player(L, france);
                        if (lua_pcall(L, 2, 0, 0) != LUA_OK) {
                            fprintf(stderr, "FATAL: InitializeAttackAircraft failed: %s\n", lua_tostring(L, -1));
                            exit(1);
                        }
                        w->actors[i].idle_fired = 0;
                        break;
                    }
                }
            }
            if (t == 200) damage_actor(L, w, hay_house, 0, 120);
            if (t == 300) kill_actor(L, w, start_jeep);
            if (t == 400) kill_actor(L, w, pill1);
            if (t == 450) kill_actor(L, w, pill2);
            if (t == 550) kill_actor(L, w, church);
            if (t == 650) kill_actor(L, w, para_hut);
            if (t == 1600) {
                for (int i = 0; i < w->num_actors; ++i) {
                    if ((w->actors[i].owner_id == france || w->actors[i].owner_id == germany) &&
                        !w->actors[i].is_dead) {
                        kill_actor(L, w, i);
                    }
                }
            }
            (void)airfields;
        }
    }

    capi_transcript_logf(tr, "mission=%s actors=%d triggers=%d", mission_name, w->num_actors, w->num_triggers);
    for (int i = 0; i < w->num_players; ++i) {
        PlayerData *p = &w->players[i];
        capi_transcript_logf(tr, "player=%s won=%d lost=%d objs=%d", p->name, p->won, p->lost, p->num_objs);
    }

    uint64_t fuel = capi_fuel_used(L);
    cleanup_world_refs(L, w);
    lua_gc(L, LUA_GCCOLLECT, 0);
    lua_close(L);

    CAPI_CHECK(w->udata_created > 0);
    CAPI_CHECK(w->udata_created == w->udata_finalized);

    MissionStats st;
    st.fuel = fuel;
    st.udata_created = w->udata_created;
    st.udata_finalized = w->udata_finalized;
    free(w);
    return st;
}

static void run_full_suite(const char *suite_dir, capi_run_mode mode, const char *label,
                           char out_sha[65], uint64_t *out_fuel, uint64_t *out_gc, uint64_t *out_events) {
    capi_transcript tr;
    capi_transcript_init(&tr, 0);

    struct {
        const char *name;
        const char *campaign;
        const char *mission;
    } missions[] = {
        {"gdi01",    "mods/cnc/scripts/campaign.lua", "mods/cnc/maps/gdi01/gdi01.lua"},
        {"gdi02",    "mods/cnc/scripts/campaign.lua", "mods/cnc/maps/gdi02/gdi02.lua"},
        {"gdi03",    "mods/cnc/scripts/campaign.lua", "mods/cnc/maps/gdi03/gdi03.lua"},
        {"nod01",    "mods/cnc/scripts/campaign.lua", "mods/cnc/maps/nod01/nod01.lua"},
        {"soviet01", "mods/ra/scripts/campaign.lua",  "mods/ra/maps/soviet-01/soviet01.lua"},
    };

    uint64_t total_fuel = 0;
    uint64_t total_gc = 0;
    for (size_t i = 0; i < sizeof(missions) / sizeof(missions[0]); ++i) {
        MissionStats st = run_mission(suite_dir, missions[i].name, missions[i].campaign, missions[i].mission, mode, &tr);
        total_fuel += st.fuel;
        total_gc += st.udata_finalized;
    }

    capi_transcript_finish(&tr, out_sha);
    *out_fuel = total_fuel;
    *out_gc = total_gc;
    *out_events = tr.events;

    printf("%s: engine=%s missions=5 events=%llu udata_gc=%llu fuel=%llu sha256=%s\n",
           label, capi_engine_name(),
           (unsigned long long)tr.events,
           (unsigned long long)total_gc,
           (unsigned long long)total_fuel,
           out_sha);
}

int main(int argc, char **argv) {
    capi_sha256_selftest();
    if (argc < 2) {
        fprintf(stderr, "usage: %s <openra-suite-dir>\n", argv[0]);
        return 2;
    }
    const char *suite_dir = argv[1];

#ifdef HARNESS_LUAGEE
    char sha_a[65], sha_b[65], sha_gc[65];
    uint64_t fuel_a = 0, fuel_b = 0, fuel_gc = 0;
    uint64_t gc_a = 0, gc_b = 0, gc_gc = 0;
    uint64_t ev_a = 0, ev_b = 0, ev_gc = 0;

    run_full_suite(suite_dir, CAPI_MODE_SEED_A,    "seed-A",    sha_a,  &fuel_a,  &gc_a,  &ev_a);
    run_full_suite(suite_dir, CAPI_MODE_SEED_B,    "seed-B",    sha_b,  &fuel_b,  &gc_b,  &ev_b);
    run_full_suite(suite_dir, CAPI_MODE_GC_STRESS, "gc-stress", sha_gc, &fuel_gc, &gc_gc, &ev_gc);

    if (strcmp(sha_a, sha_b) != 0 || fuel_a != fuel_b || gc_a != gc_b) {
        fprintf(stderr, "FAIL: OpenRA Seed A != Seed B\n");
        return 1;
    }
    if (strcmp(sha_a, sha_gc) != 0 || gc_a != gc_gc) {
        fprintf(stderr, "FAIL: OpenRA Seed A != GC stress\n");
        return 1;
    }
#else
    char sha_ref[65];
    uint64_t fuel_ref = 0, gc_ref = 0, ev_ref = 0;
    run_full_suite(suite_dir, CAPI_MODE_SEED_A, capi_engine_name(), sha_ref, &fuel_ref, &gc_ref, &ev_ref);
#endif
    return 0;
}
