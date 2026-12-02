//! Supreme Commander: Forged Alliance Forever (`FAForever/fa`) core Lua deterministic stress harness for `luagee`.
//!
//! Loads 10 pinned, SHA-256-verified upstream FAF core modules from `temp/suites/faf/` (fetched by
//! `tools/suites/fetch_faf.sh`; never vendored into git or any Cargo package):
//!
//!   Unmodified pure Lua 5.1 (ZERO syntax transformation):
//!     - `lua/system/repr.lua`
//!     - `lua/system/dkson.lua`
//!     - `lua/system/SingleEvent.lua`
//!     - `lua/system/MultiEvent.lua`
//!
//!   Moho Lua 5.0 + FA-Binary-Patches `{&H &A}` (normalized in-memory without touching files on disk):
//!     - `lua/system/utils.lua`
//!     - `lua/system/class.lua`
//!     - `lua/system/trashbag.lua`
//!     - `lua/system/setutils.lua`
//!     - `lua/shared/Subject.lua`
//!     - `lua/shared/observable.lua`
//!
//! Exercises deep `Class`/`State`/`ChangeState` inheritance, `TrashBag` (`__mode = "v"`), weak-key/weak-value/weak-kv
//! caches, `SingleEvent`/`MultiEvent`/`Subject`/`observable`, `utils`/`setutils`/`Vector`/`Quaternion`, `repr`, and
//! `dkson`, plus `luagee` ephemeron-cycle collection verification.
//!
//! Verifies AND pins golden SHA-256 hashes across:
//!   1. Hash-key independence (`Keys::hash` Seed A vs Seed B -> bit-identical SHA-256 & fuel)
//!   2. GC determinism (`GcStress::Off` vs `GcStress::Incremental` -> bit-identical SHA-256)
//!   3. Cross-architecture WASM determinism (native x86-64 vs `wasm32-wasip1` under `wasmtime`)
//!   4. Reference LuaJIT `-joff` equivalence (`sorted_sha256` matches `tools/suites/faf_ref.lua`)
//!
//! Usage:
//!   faf_suite [--hash-key H0,H1] [--gc-stress off|incremental|full] [--verify-all | --bench] <faf-dir>

#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use luagee::{GcStress, Keys, Limits, Lua, MathMode, TableId, Value, Vm};

const FAF_LIMITS: Limits = Limits::DEFAULT
    .with_fuel_per_call(1 << 32)
    .with_fuel_per_tick(1 << 33)
    .with_memory(128 << 20)
    .with_scripts_size(16 << 20)
    .with_module_size(2 << 20)
    .with_module_count(1024)
    .with_math_mode(MathMode::Deterministic);

const DEFAULT_HASH_A: [u64; 2] = [0x4641_465f_5345_4544, 0x0102_0304_0506_0708];
const DEFAULT_HASH_B: [u64; 2] = [0xdead_beef_cafe_babe, 0xfeed_face_1337_c0de];
const RANDOM_SEED: u64 = 0x5355_5043_4f4d_4641;

/// Pinned golden hashes for the FAF suite (verified across Seed A/B, GcStress::Incremental, wasm32-wasip1, and LuaJIT -joff).
const GOLDEN_RAW_PAIRS_SHA256: &str =
    "039422df9b60670505aad7e8ae9e30b1bc14e494edbab9f5adf2e0da86920435";
const GOLDEN_SORTED_SHA256: &str =
    "0527512eeec90578aeacc8b22342d4863b37e3781ef79417d531094faf101914";
const GOLDEN_EPHEMERON_SHA256: &str =
    "de8b2b07e00483fa810519f4d550ac5ac898796bc66c05003d5281f952751c90";
const GOLDEN_FUEL: u64 = 200_950;

/// Minimal deterministic Moho Lua 5.0 runtime prelude shared verbatim with `tools/suites/faf_ref.lua`.
const MOHO_PRELUDE: &str = r##"
math.mod = math.fmod
string.gfind = string.gmatch
table.new = table.new or require("table.new")

function __moho_iter(f, s, v)
    if type(f) == "table" then
        return next, f, nil
    end
    return f, s, v
end

function table.empty(t)
    if type(t) ~= "table" then return true end
    return next(t) == nil
end

function table.getsize(t)
    if type(t) ~= "table" then return 0 end
    local n = 0
    for _ in pairs(t) do n = n + 1 end
    return n
end

function LOG(...) end
function WARN(...) end
function SPEW(...) end

Random = math.random

debug = debug or {}
debug.allocatedsize = function(t)
    if type(t) ~= "table" then return 0 end
    local n = 0
    for _ in pairs(t) do n = n + 1 end
    return n * 16
end

local _vec_field_idx = { x = 1, y = 2, z = 3, w = 4 }
local _vec_mt = {
    __index = function(self, k)
        local idx = _vec_field_idx[k]
        if idx then return rawget(self, idx) end
        return nil
    end,
}

function Vector2(x, y)
    return setmetatable({ x or 0, y or 0 }, _vec_mt)
end

function Vector(x, y, z)
    return setmetatable({ x or 0, y or 0, z or 0 }, _vec_mt)
end

-- Deterministic cooperative thread stubs used by ChangeState / SingleEvent / MultiEvent.
local _thread_seq = 0
local _active_threads = {}
local _current_thread = nil

local _thread_mt = {
    __index = {
        Destroy = function(self)
            if not self._destroyed then
                self._destroyed = true
                _active_threads[self._id] = nil
            end
        end,
    },
}

function ForkThread(fn, ...)
    _thread_seq = _thread_seq + 1
    local args = { ... }
    local n = select("#", ...)
    local th = setmetatable({
        _id = _thread_seq,
        _destroyed = false,
        _ran = false,
    }, _thread_mt)
    _active_threads[th._id] = th
    local prev = _current_thread
    _current_thread = th
    fn(unpack(args, 1, n))
    _current_thread = prev
    th._ran = true
    return th
end

function KillThread(th)
    if th and th.Destroy then th:Destroy() end
end

function CurrentThread()
    return _current_thread
end

function ResumeThread(th)
    if th then th._resumed = (th._resumed or 0) + 1 end
end

function SuspendCurrentThread()
end
"##;

/// Heavy deterministic SupCom FAF simulation workload exercising every loaded real upstream FAF module:
///   - `class.lua`: `Class`, `ClassSimple`, `ClassUnit`, `ClassWeapon`, `ClassProjectile`, `ClassShield`,
///     multiple inheritance, `Hierarchy` override resolution, `State` + `ChangeState` transitions
///   - `trashbag.lua`: `TrashBag` (`__mode = "v"`) weak-value collection + idempotent `Destroy()`
///   - Weak tables: `__mode = "k"`, `"v"`, `"kv"` entity caches across creation/destruction waves
///   - `SingleEvent.lua`, `MultiEvent.lua`, `Subject.lua`, `observable.lua`: event dispatch
///   - `utils.lua`, `setutils.lua`: `table.deepcopy`, `table.merged`, `table.sorted`, `table.map`,
///     `table.filter`, `table.equal`, `string.split`, `string.commaFormat`, `string.splitCamelCase`,
///     `Vector`/`Quaternion` math, set `Union`/`Intersection`/`Subtract`/`PredicateFilter`
///   - `repr.lua` & `dkson.lua`: table inspection and JSON encode/decode round-trip.
const FAF_SIM_WORKLOAD: &str = r#"
local function normalize_repr(s)
    return (s:gsub("table: 0x%x+", "table: <ptr>"))
end

-- 1. Build a realistic SupCom FAF multi-inheritance class hierarchy with States & diamond override resolution.
local destroy_log = {}
local state_log = {}

local RootBase = Class {
    tag = function(self) return "root" end,
    base_val = 10,
}
local LeftBranch = Class(RootBase) {
    tag = function(self) return "left" end,
    left_val = 20,
}
local RightBranch = Class(RootBase) {
    right_val = 30,
}
-- Diamond inheritance: LeftBranch overrides `tag` from RootBase; FAF `Hierarchy` resolves `LeftBranch.tag`!
local DiamondChild = Class(LeftBranch, RightBranch) {}
local diamond_inst = DiamondChild()
assert(diamond_inst:tag() == "left" and diamond_inst.left_val == 20 and diamond_inst.right_val == 30)

-- Unrelated conflicting bases must raise ambiguity error from `class.lua`.
local ConflictA = Class { clash = 1 }
local ConflictB = Class { clash = 2 }
local ambig_ok, ambig_err = pcall(function() return Class(ConflictA, ConflictB) {} end)
assert(not ambig_ok and tostring(ambig_err):find("ambiguous", 1, true))

local EffectHandle = ClassSimple {
    __init = function(self, id, kind)
        self.id = id
        self.kind = kind
        self.destroyed = 0
    end,
    Destroy = function(self)
        self.destroyed = self.destroyed + 1
        destroy_log[#destroy_log + 1] = self.kind .. ":" .. self.id .. ":" .. self.destroyed
    end,
}

local ArmorMixin = Class {
    armor_type = "Normal",
    base_armor = 12,
    ComputeMitigation = function(self, dmg)
        return math.floor(dmg * 100 / (100 + self.base_armor))
    end,
}

local EconomyMixin = Class {
    mass_cost = 100,
    energy_cost = 500,
    EconomyScore = function(self)
        return self.mass_cost * 3 + math.floor(self.energy_cost / 10)
    end,
}

local SimEntity = Class(ArmorMixin, EconomyMixin) {
    faction = "UEF",
    __init = function(self, id, pos)
        self.id = id
        self.pos = pos
        self.hp = 100
        self.alive = true
        self.Trash = TrashBag()
        self.events = {}
    end,
    OnEnterState = function(self)
        state_log[#state_log + 1] = "enter:" .. self.id .. ":" .. (self.state_tag or "base")
    end,
    OnExitState = function(self)
        state_log[#state_log + 1] = "exit:" .. self.id .. ":" .. (self.state_tag or "base")
    end,
    IdleState = State {
        state_tag = "idle",
        OnEnterState = function(self)
            state_log[#state_log + 1] = "idle_enter:" .. self.id
        end,
    },
    CombatState = State {
        state_tag = "combat",
        base_armor = 25,
        OnEnterState = function(self)
            state_log[#state_log + 1] = "combat_enter:" .. self.id
        end,
    },
    DeadState = State {
        state_tag = "dead",
        OnEnterState = function(self)
            self.alive = false
            state_log[#state_log + 1] = "dead_enter:" .. self.id
        end,
    },
    TakeDamage = function(self, raw)
        local dealt = self:ComputeMitigation(raw)
        self.hp = self.hp - dealt
        if self.hp <= 0 and self.alive then
            ChangeState(self, self.DeadState)
        end
        return dealt
    end,
    Destroy = function(self)
        self.alive = false
        self.Trash:Destroy()
    end,
}

local CommandUnit = Class(SimEntity) {
    mass_cost = 1800,
    energy_cost = 12000,
    base_armor = 40,
    veterancy = 0,
    __post_init = function(self)
        self.hp = 240
        self.ready_evt = SingleEvent()
        self.damage_evt = MultiEvent()
    end,
    AddVet = function(self, kills)
        self.veterancy = self.veterancy + kills
        self.hp = self.hp + kills * 15
    end,
}

-- Also exercise ClassWeapon, ClassShield, ClassProjectile, ClassUnit factories from class.lua.
local BeamWeapon = ClassWeapon {
    __init = function(self, owner)
        self.owner = owner
        self.dps = 45
    end,
}

local DomeShield = ClassShield {
    __init = function(self, spec, owner)
        self.max_hp = spec.max_hp
        self.hp = spec.max_hp
        self.owner = owner
    end,
}

local HeavyShell = ClassProjectile {
    damage = 65,
}

local LandUnit = ClassUnit {
    __init = function(self)
        self.hp = 120
        self.Trash = TrashBag()
    end,
}

-- 2. Exercise Subject, observable, SingleEvent, MultiEvent.
local telemetry = {}
local subject = Subject("sim_events")
subject:Subscribe(function(ev)
    telemetry[#telemetry + 1] = "sub_a:" .. ev.kind .. ":" .. ev.id
end, "alpha")
subject:Subscribe(function(ev)
    telemetry[#telemetry + 1] = "sub_b:" .. ev.kind .. ":" .. ev.id
end, "beta")

local obs = Create()
local obs_log = {}
obs:AddObserver(function(val) obs_log[#obs_log + 1] = "obs1=" .. val end, "o1")
obs:AddObserver(function(val) obs_log[#obs_log + 1] = "obs2=" .. (val * 2) end, "o2")

-- 3. Weak caches: weak-key (non-cyclic, portable across luagee + LuaJIT), weak-value, and weak-kv.
local weak_k_meta = setmetatable({}, { __mode = "k" })
local weak_v_proj = setmetatable({}, { __mode = "v" })
local weak_kv_memo = setmetatable({}, { __mode = "kv" })

local live_units = {}
local anchored_effects = {}
local anchored_projectiles = {}
local anchored_memo_keys = {}
local anchored_memo_vals = {}
local total_damage = 0
local shield_absorbs = 0

-- 4. Run 48 deterministic simulation waves creating units, weapons, shields, projectiles, effects, TrashBags.
for wave = 1, 48 do
    local p = Vector(wave * 1.5, 0.25 * wave, -wave * 0.5)
    local delta = Vector(0.5, 1.0, 0.25)
    local moved = p + delta
    local q1 = Quaternion(0, math.sin(wave * 0.1), 0, math.cos(wave * 0.1))
    local q2 = Quaternion(math.sin(wave * 0.05), 0, 0, math.cos(wave * 0.05))
    local q_prod = q1 * q2

    local u = CommandUnit(wave, moved)
    local w = BeamWeapon(u)
    local sh = DomeShield({ max_hp = 80 + wave * 2 }, u)
    local lu = LandUnit()
    assert(lu.hp == 120 and lu.Trash:Empty())

    -- Attach 4 effects into TrashBag: effects 1 & 3 remain rooted; effects 2 & 4 go out of scope so weak-v GC clears them!
    local e1 = u.Trash:Add(EffectHandle(wave * 10 + 1, "beam"))
    local e3 = u.Trash:Add(EffectHandle(wave * 10 + 3, "shield_glow"))
    anchored_effects[#anchored_effects + 1] = e1
    anchored_effects[#anchored_effects + 1] = e3
    do
        local e2 = u.Trash:Add(EffectHandle(wave * 10 + 2, "transient_spark"))
        local e4 = u.Trash:Add(EffectHandle(wave * 10 + 4, "transient_smoke"))
        assert(e2.id > 0 and e4.id > 0)
    end

    -- Populate weak-key metadata cache (value does NOT reference key -> portable across LuaJIT & luagee).
    weak_k_meta[u] = { wave = wave, dps = w.dps, qx = math.floor(q_prod[1] * 10000), econ = u:EconomyScore() }

    -- Populate weak-value projectile cache (keep only multiples of 3 rooted).
    local proj = HeavyShell()
    proj.id = wave
    weak_v_proj["p" .. wave] = proj
    if math.mod(wave, 3) == 0 then
        anchored_projectiles[#anchored_projectiles + 1] = proj
    end

    -- Populate weak-kv memo cache (keep only multiples of 4 rooted on both ends).
    local mk = { tag = "mk" .. wave }
    local mv = { score = wave * 7 }
    weak_kv_memo[mk] = mv
    if math.mod(wave, 4) == 0 then
        anchored_memo_keys[#anchored_memo_keys + 1] = mk
        anchored_memo_vals[#anchored_memo_vals + 1] = mv
    end

    -- Exercise State transitions and events.
    ChangeState(u, u.IdleState)
    ChangeState(u, u.CombatState)

    local evt_hits = 0
    u.ready_evt:OnEvent(function(arg) evt_hits = evt_hits + arg end, wave)
    u.ready_evt:EventSet()
    u.damage_evt:AddCallback(function(arg) evt_hits = evt_hits + arg end, 3)
    u.damage_evt:AddCallback(function(arg) evt_hits = evt_hits + arg end, 5)
    u.damage_evt:EventSet()
    assert(evt_hits == wave + 8)

    if math.mod(wave, 6) == 0 then
        subject:Next({ kind = "wave", id = wave })
        obs:Set(wave)
    end

    -- Combat damage & shield absorption.
    local incoming = 35 + math.mod(wave * 17, 90)
    if sh.hp >= incoming then
        sh.hp = sh.hp - incoming
        shield_absorbs = shield_absorbs + incoming
    else
        local rem = incoming - sh.hp
        shield_absorbs = shield_absorbs + sh.hp
        sh.hp = 0
        total_damage = total_damage + u:TakeDamage(rem)
    end
    u:AddVet(math.mod(wave, 4))

    -- Keep odd waves alive, destroy even waves after collecting unrooted weak-v TrashBag entries.
    if math.mod(wave, 2) == 1 then
        live_units[#live_units + 1] = u
    else
        -- Force full GC before TrashBag:Destroy() so transient_spark / transient_smoke are deterministically
        -- reclaimed from the weak-value TrashBag BEFORE Destroy() iterates!
        collectgarbage("collect")
        collectgarbage("collect")
        u:Destroy()
        -- Verify TrashBag:Destroy() is idempotent and leaves bag empty.
        assert(u.Trash:Empty())
        u:Destroy()
    end
end

-- Unsubscribe one listener and fire a final event.
subject:Unsubscribe("beta")
subject:Next({ kind = "final", id = 999 })

-- Final full GC pass to settle all weak tables deterministically.
collectgarbage("collect")
collectgarbage("collect")

local weak_k_alive = table.getsize(weak_k_meta)
local weak_v_alive = table.getsize(weak_v_proj)
local weak_kv_alive = table.getsize(weak_kv_memo)
assert(weak_k_alive == 24, "expected 24 live units in weak_k_meta, got " .. weak_k_alive)
assert(weak_v_alive == 16, "expected 16 anchored projectiles in weak_v_proj, got " .. weak_v_alive)
assert(weak_kv_alive == 12, "expected 12 anchored kv pairs in weak_kv_memo, got " .. weak_kv_alive)

-- Verify weak-value TrashBag GC reclaimed all transient effects before Destroy(): 24 destroyed waves * 2 rooted effects = 48.
assert(#destroy_log == 48, "expected 48 rooted effects destroyed, got " .. #destroy_log)
for i = 1, #destroy_log do
    assert(not destroy_log[i]:find("transient_", 1, true), "transient effect survived TrashBag weak-v GC: " .. destroy_log[i])
end

-- Verify live units still have intact metadata in weak_k_meta.
local live_econ_sum = 0
local live_hp_sum = 0
for i = 1, #live_units do
    local u = live_units[i]
    local m = assert(weak_k_meta[u], "missing weak_k_meta for live unit " .. u.id)
    live_econ_sum = live_econ_sum + m.econ
    live_hp_sum = live_hp_sum + u.hp
end

-- 5. Exercise real `lua/system/utils.lua` & `lua/system/setutils.lua` functions.
local base_cfg = {
    faction = "UEF",
    tier = 3,
    stats = { hp = 240, dps = 45, range = 28 },
    tags = { "LAND", "DIRECTFIRE", "TECH3" },
}
local copy_cfg = table.deepcopy(base_cfg)
assert(table.equal(base_cfg.stats, copy_cfg.stats))
local merged_cfg = table.merged(base_cfg.stats, { dps = 60, regen = 5 })
local mapped = table.map({ 1, 2, 3, 4, 5, 6 }, function(v) return v * v end)
local filtered = table.filter(mapped, function(v) return v > 10 end)
local sorted_nums = table.sorted({ 42, 7, 19, 3, 99, 15 })

local set_a = { UEF = true, CYBRAN = true, AEON = true }
local set_b = { AEON = true, SERAPHIM = true }
local set_u = Union(set_a, set_b)
local set_i = Intersection(set_a, set_b)
local set_d = Subtract(set_a, set_b)
local set_f = PredicateFilter(set_u, function(k) return #k >= 4 end)

local split_words = string.split("UEF:CYBRAN:AEON:SERAPHIM", ":")
local camel = string.splitCamelCase("SupportCommanderUnit")
local comma = string.commaFormat(1234567)

-- 6. Exercise real unmodified `lua/system/repr.lua` and `lua/system/dkson.lua`.
local summary_for_encode = {
    live_count = #live_units,
    weak_counts = { k = weak_k_alive, v = weak_v_alive, kv = weak_kv_alive },
    totals = { damage = total_damage, shield = shield_absorbs, econ = live_econ_sum, hp = live_hp_sum },
    merged = merged_cfg,
    sorted = sorted_nums,
    camel = camel,
    comma = comma,
    split = split_words,
}
local repr_str = normalize_repr(repr(summary_for_encode, { depth = 4 }))
local json_str = json.encode(summary_for_encode, { keyorder = {
    "live_count", "weak_counts", "totals", "merged", "sorted", "camel", "comma", "split",
    "k", "v", "kv", "damage", "shield", "econ", "hp", "dps", "range", "regen",
} })
local decoded, dec_pos, dec_err = json.decode(json_str, 1, nil)
assert(dec_err == nil, "dkson decode error: " .. tostring(dec_err))
assert(decoded.live_count == 24 and decoded.totals.econ == live_econ_sum)

-- Canonicalize order-sensitive logs that come from `pairs()` over string-keyed subscriber tables
-- so sorted cross-interpreter comparison with LuaJIT -joff is invariant to C LuaJIT hash buckets.
local sorted_telemetry = table.sorted(telemetry)
local sorted_obs_log = table.sorted(obs_log)
local sorted_destroy_log = table.sorted(destroy_log)

FAF_SIM_RESULT = {
    diamond_tag = diamond_inst:tag(),
    ambig_caught = not ambig_ok,
    live_units = #live_units,
    weak_k_alive = weak_k_alive,
    weak_v_alive = weak_v_alive,
    weak_kv_alive = weak_kv_alive,
    total_damage = total_damage,
    shield_absorbs = shield_absorbs,
    live_econ_sum = live_econ_sum,
    live_hp_sum = live_hp_sum,
    destroy_count = #destroy_log,
    state_count = #state_log,
    state_log = state_log,
    sorted_destroy_log = sorted_destroy_log,
    sorted_telemetry = sorted_telemetry,
    sorted_obs_log = sorted_obs_log,
    merged_cfg = merged_cfg,
    filtered_count = table.getsize(filtered),
    sorted_nums = sorted_nums,
    sets = { union = set_u, inter = set_i, diff = set_d, filt = set_f },
    strings = { camel = camel, comma = comma, joined = string.join(split_words, "|") },
    repr_str = repr_str,
    json_len = #json_str,
    decoded_econ = decoded.totals.econ,
}
"#;

/// `luagee`-specific deterministic ephemeron-cycle verification (Lua 5.1/LuaJIT lacks true ephemeron
/// cycle collection, whereas `luagee` implements deterministic ephemerons for `__mode = "k"`).
const EPHEMERON_CYCLE_CHECK: &str = r#"
local eph = setmetatable({}, { __mode = "k" })
local roots = {}

-- 1. Build 16 rooted 4-hop ephemeron chains (root -> n1 -> n2 -> n3 -> payload) where each value references its key!
for i = 1, 16 do
    local k0 = { id = i, hop = 0 }
    local k1 = { id = i, hop = 1 }
    local k2 = { id = i, hop = 2 }
    local k3 = { id = i, hop = 3 }
    eph[k0] = { owner = k0, next_node = k1, tag = "chain_" .. i }
    eph[k1] = { owner = k1, next_node = k2 }
    eph[k2] = { owner = k2, next_node = k3 }
    eph[k3] = { owner = k3, score = i * i + 100 }
    roots[i] = k0
end

-- 2. Build 32 unrooted self-referential and mutual ephemeron cycles (MUST all be collected under ephemeron GC!).
for i = 1, 32 do
    local a = { dead = i, side = "a" }
    local b = { dead = i, side = "b" }
    eph[a] = { self_ref = a, peer = b, payload = string.rep("x", 32) }
    eph[b] = { self_ref = b, peer = a, payload = string.rep("y", 32) }
end

collectgarbage("collect")
collectgarbage("collect")

local alive_entries = 0
for _ in pairs(eph) do
    alive_entries = alive_entries + 1
end
assert(alive_entries == 64, "expected exactly 16*4=64 rooted ephemeron entries, got " .. alive_entries)

local scores = {}
for i = 1, 16 do
    local k0 = roots[i]
    local k1 = eph[k0].next_node
    local k2 = eph[k1].next_node
    local k3 = eph[k2].next_node
    scores[i] = eph[k3].score
end

FAF_EPHEMERON_RESULT = {
    alive_entries = alive_entries,
    dead_cycles_reclaimed = 64,
    scores = scores,
}
"#;

/// Module load specification: `(relative_path, needs_moho_lua50_shim)`.
const FAF_MODULES: &[(&str, bool)] = &[
    ("lua/system/utils.lua", true),
    ("lua/system/repr.lua", false),
    ("lua/system/dkson.lua", false),
    ("lua/system/class.lua", true),
    ("lua/system/trashbag.lua", true),
    ("lua/system/SingleEvent.lua", false),
    ("lua/system/MultiEvent.lua", false),
    ("lua/system/setutils.lua", true),
    ("lua/shared/Subject.lua", true),
    ("lua/shared/observable.lua", true),
];

/// Deterministic, string- and comment-aware Moho Lua 5.0 -> Lua 5.1 normalizer (leaves downloaded files untouched):
///   1. `{&H &A}` (FA-Binary-Patches table prealloc) -> `table.new(A, H)`
///   2. `function ...(...)` -> injects ` local arg = { n = select('#', ...), ... };` immediately after `)`
///   3. `for <vars> in <expr> do` -> `for <vars> in __moho_iter(<expr>) do`
///
/// Mirrored identically in `tools/suites/faf_ref.lua` so `luagee` and reference LuaJIT `-joff` run the exact same code.
fn normalize_moho_lua50(src: &[u8]) -> Vec<u8> {
    #[derive(Clone, Debug)]
    enum Tok {
        Word(Vec<u8>),
        Other(Vec<u8>),
    }
    impl Tok {
        fn bytes(&self) -> &[u8] {
            match self {
                Tok::Word(b) | Tok::Other(b) => b,
            }
        }
    }

    // Step 1: Tokenize preserving strings, comments, and whitespace verbatim.
    let mut toks: Vec<Tok> = Vec::new();
    let mut i = 0;
    let n = src.len();
    while i < n {
        let b = src[i];
        // Short string
        if b == b'"' || b == b'\'' {
            let start = i;
            let quote = b;
            i += 1;
            while i < n {
                let c = src[i];
                i += 1;
                if c == b'\\' && i < n {
                    i += 1;
                } else if c == quote {
                    break;
                }
            }
            toks.push(Tok::Other(src[start..i].to_vec()));
            continue;
        }
        // Long string
        if b == b'[' {
            if let Some(eqs) = long_bracket_open(src, i) {
                let end = find_long_bracket_close(src, i + 2 + eqs, eqs);
                toks.push(Tok::Other(src[i..end].to_vec()));
                i = end;
                continue;
            }
        }
        // Comments
        if b == b'-' && src.get(i + 1) == Some(&b'-') {
            if let Some(eqs) = long_bracket_open(src, i + 2) {
                let end = find_long_bracket_close(src, i + 4 + eqs, eqs);
                toks.push(Tok::Other(src[i..end].to_vec()));
                i = end;
            } else {
                let start = i;
                while i < n && src[i] != b'\n' {
                    i += 1;
                }
                toks.push(Tok::Other(src[start..i].to_vec()));
            }
            continue;
        }
        // FA-Binary-Patches table prealloc `{&H &A}` -> `table.new(A, H)`
        if b == b'{' && src.get(i + 1) == Some(&b'&') {
            if let Some((end, h, a)) = parse_prealloc_table(src, i) {
                toks.push(Tok::Other(format!("table.new({a}, {h})").into_bytes()));
                i = end;
                continue;
            }
        }
        // Vararg `...`
        if b == b'.' && src.get(i + 1) == Some(&b'.') && src.get(i + 2) == Some(&b'.') {
            toks.push(Tok::Other(b"...".to_vec()));
            i += 3;
            continue;
        }
        // Identifiers / keywords
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < n && (src[i].is_ascii_alphanumeric() || src[i] == b'_') {
                i += 1;
            }
            toks.push(Tok::Word(src[start..i].to_vec()));
            continue;
        }
        // Whitespace chunk
        if b.is_ascii_whitespace() {
            let start = i;
            while i < n && src[i].is_ascii_whitespace() {
                i += 1;
            }
            toks.push(Tok::Other(src[start..i].to_vec()));
            continue;
        }
        toks.push(Tok::Other(vec![b]));
        i += 1;
    }

    let is_trivia = |t: &Tok| -> bool {
        match t {
            Tok::Other(b) => b.starts_with(b"--") || b.iter().all(|c| c.is_ascii_whitespace()),
            Tok::Word(_) => false,
        }
    };
    let is_word = |t: &Tok, w: &[u8]| matches!(t, Tok::Word(b) if b.as_slice() == w);
    let is_punct = |t: &Tok, p: &[u8]| matches!(t, Tok::Other(b) if b.as_slice() == p);

    // Step 2: Emit tokens while applying `function ...(...)` vararg `arg` injection and `for ... in <expr> do`.
    let mut out = Vec::with_capacity(src.len() + 1024);
    let mut idx = 0;
    let len = toks.len();
    while idx < len {
        // Check `function [name] ( params )`
        if is_word(&toks[idx], b"function") {
            let start = idx;
            let mut j = idx + 1;
            // Skip optional function name (`a.b:c`) and trivia up to `(`
            while j < len && !is_punct(&toks[j], b"(") {
                j += 1;
            }
            if j < len && is_punct(&toks[j], b"(") {
                let open_p = j;
                let mut k = open_p + 1;
                let mut has_vararg = false;
                while k < len && !is_punct(&toks[k], b")") {
                    if is_punct(&toks[k], b"...") {
                        has_vararg = true;
                    }
                    k += 1;
                }
                if k < len && is_punct(&toks[k], b")") && has_vararg {
                    for t in &toks[start..=k] {
                        out.extend_from_slice(t.bytes());
                    }
                    out.extend_from_slice(b" local arg = { n = select('#', ...), ... };");
                    idx = k + 1;
                    continue;
                }
            }
        }

        // Check `for <vars> in <expr> do`
        if is_word(&toks[idx], b"for") {
            let mut j = idx + 1;
            let mut saw_in = None;
            while j < len {
                if is_trivia(&toks[j]) {
                    j += 1;
                    continue;
                }
                if is_punct(&toks[j], b"=") {
                    break;
                }
                if is_word(&toks[j], b"in") {
                    saw_in = Some(j);
                    break;
                }
                if is_word(&toks[j], b"do") {
                    break;
                }
                j += 1;
            }
            if let Some(in_idx) = saw_in {
                let mut k = in_idx + 1;
                let mut depth = 0i32;
                let mut do_idx = None;
                while k < len {
                    if is_punct(&toks[k], b"(")
                        || is_punct(&toks[k], b"[")
                        || is_punct(&toks[k], b"{")
                    {
                        depth += 1;
                    } else if is_punct(&toks[k], b")")
                        || is_punct(&toks[k], b"]")
                        || is_punct(&toks[k], b"}")
                    {
                        depth -= 1;
                    } else if depth == 0 && is_word(&toks[k], b"do") {
                        do_idx = Some(k);
                        break;
                    }
                    k += 1;
                }
                if let Some(do_pos) = do_idx {
                    for t in &toks[idx..=in_idx] {
                        out.extend_from_slice(t.bytes());
                    }
                    out.extend_from_slice(b" __moho_iter(");
                    for t in &toks[in_idx + 1..do_pos] {
                        out.extend_from_slice(t.bytes());
                    }
                    out.extend_from_slice(b") ");
                    out.extend_from_slice(toks[do_pos].bytes());
                    idx = do_pos + 1;
                    continue;
                }
            }
        }

        out.extend_from_slice(toks[idx].bytes());
        idx += 1;
    }
    out
}

fn parse_prealloc_table(src: &[u8], pos: usize) -> Option<(usize, usize, usize)> {
    // Matches `{&<hash_digits> &<arr_digits>}`
    let mut i = pos + 2; // after `{&`
    let h_start = i;
    while i < src.len() && src[i].is_ascii_digit() {
        i += 1;
    }
    if i == h_start {
        return None;
    }
    let h: usize = std::str::from_utf8(&src[h_start..i]).ok()?.parse().ok()?;
    while i < src.len() && src[i].is_ascii_whitespace() {
        i += 1;
    }
    if src.get(i) != Some(&b'&') {
        return None;
    }
    i += 1;
    let a_start = i;
    while i < src.len() && src[i].is_ascii_digit() {
        i += 1;
    }
    if i == a_start {
        return None;
    }
    let a: usize = std::str::from_utf8(&src[a_start..i]).ok()?.parse().ok()?;
    while i < src.len() && src[i].is_ascii_whitespace() {
        i += 1;
    }
    if src.get(i) != Some(&b'}') {
        return None;
    }
    Some((i + 1, h, a))
}

fn long_bracket_open(src: &[u8], pos: usize) -> Option<usize> {
    if src.get(pos) != Some(&b'[') {
        return None;
    }
    let mut j = pos + 1;
    while src.get(j) == Some(&b'=') {
        j += 1;
    }
    if src.get(j) == Some(&b'[') {
        Some(j - pos - 1)
    } else {
        None
    }
}

fn find_long_bracket_close(src: &[u8], mut i: usize, eqs: usize) -> usize {
    let n = src.len();
    while i < n {
        if src[i] == b']' && i + 1 + eqs < n {
            let mut ok = true;
            for k in 0..eqs {
                if src[i + 1 + k] != b'=' {
                    ok = false;
                    break;
                }
            }
            if ok && src[i + 1 + eqs] == b']' {
                return i + 2 + eqs;
            }
        }
        i += 1;
    }
    n
}

struct RunSummary {
    raw_pairs_sha256: String,
    sorted_sha256: String,
    ephemeron_sha256: String,
    modules_unmodified: usize,
    modules_shimmed: usize,
    fuel_spent: u64,
    peak_memory: usize,
    final_memory: usize,
    elapsed_ms: u128,
}

fn run_faf(root: &Path, hash_key: [u64; 2], gc_stress: GcStress) -> Result<RunSummary, String> {
    let began = Instant::now();
    let keys = Keys {
        hash: hash_key,
        random: RANDOM_SEED,
    };
    let mut lua = Lua::new(FAF_LIMITS, keys).map_err(|e| format!("Lua::new failed: {e}"))?;
    lua.set_gc_stress(gc_stress);

    let mut total_fuel: u64 = 0;
    let mut peak_memory: usize = lua.memory();

    let mut run_chunk = |lua: &mut Lua, name: &str, src: &[u8]| -> Result<Vec<Value>, String> {
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let res = lua.exec(name, src).map_err(|e| format!("{name}: {e}"));
        let after = lua.tick_fuel_left();
        total_fuel = total_fuel.saturating_add(before.saturating_sub(after));
        peak_memory = peak_memory.max(lua.memory());
        res
    };

    run_chunk(&mut lua, "moho_prelude", MOHO_PRELUDE.as_bytes())?;

    let mut modules_unmodified = 0usize;
    let mut modules_shimmed = 0usize;
    for &(rel, needs_shim) in FAF_MODULES {
        let full = root.join(rel);
        let raw = std::fs::read(&full).map_err(|e| format!("read {}: {e}", full.display()))?;
        if needs_shim {
            let shimmed = normalize_moho_lua50(&raw);
            run_chunk(&mut lua, rel, &shimmed)?;
            modules_shimmed += 1;
        } else {
            // Pure Lua 5.1 upstream module loaded byte-for-byte unmodified!
            run_chunk(&mut lua, rel, &raw)?;
            modules_unmodified += 1;
        }
    }

    run_chunk(&mut lua, "faf_sim_workload", FAF_SIM_WORKLOAD.as_bytes())?;

    let res_val = lua
        .global("FAF_SIM_RESULT")
        .map_err(|e| format!("read FAF_SIM_RESULT: {e}"))?;
    let Value::Table(res_tbl) = res_val else {
        return Err("FAF_SIM_RESULT is not a table".to_owned());
    };

    let mut raw_hasher = Sha256::new();
    let mut stack = Vec::new();
    hash_table_pairs(lua.vm(), res_tbl, &mut stack, &mut raw_hasher)?;
    let raw_pairs_sha256 = raw_hasher.finalize_hex();

    let mut sorted_hasher = Sha256::new();
    stack.clear();
    hash_table_sorted(lua.vm(), res_tbl, &mut stack, &mut sorted_hasher)?;
    let sorted_sha256 = sorted_hasher.finalize_hex();

    // Run luagee's strict ephemeron-cycle collection check as well.
    run_chunk(
        &mut lua,
        "faf_ephemeron_check",
        EPHEMERON_CYCLE_CHECK.as_bytes(),
    )?;
    let eph_val = lua
        .global("FAF_EPHEMERON_RESULT")
        .map_err(|e| format!("read FAF_EPHEMERON_RESULT: {e}"))?;
    let Value::Table(eph_tbl) = eph_val else {
        return Err("FAF_EPHEMERON_RESULT is not a table".to_owned());
    };
    let mut eph_hasher = Sha256::new();
    stack.clear();
    hash_table_pairs(lua.vm(), eph_tbl, &mut stack, &mut eph_hasher)?;
    let ephemeron_sha256 = eph_hasher.finalize_hex();

    let final_memory = lua.memory();
    peak_memory = peak_memory.max(final_memory);

    Ok(RunSummary {
        raw_pairs_sha256,
        sorted_sha256,
        ephemeron_sha256,
        modules_unmodified,
        modules_shimmed,
        fuel_spent: total_fuel,
        peak_memory,
        final_memory,
        elapsed_ms: began.elapsed().as_millis(),
    })
}

fn hash_table_pairs(
    vm: &mut Vm,
    tbl: TableId,
    ancestors: &mut Vec<TableId>,
    hasher: &mut Sha256,
) -> Result<(), String> {
    if let Some(pos) = ancestors.iter().position(|&t| t == tbl) {
        hasher.update(format!("C{pos};").as_bytes());
        return Ok(());
    }
    ancestors.push(tbl);
    hasher.update(b"T{");
    let mut key = Value::Nil;
    while let Some((k, v)) = vm.raw_next(tbl, key).map_err(|_| "raw_next failed")? {
        hash_value_pairs(vm, k, ancestors, hasher)?;
        hasher.update(b"=");
        hash_value_pairs(vm, v, ancestors, hasher)?;
        hasher.update(b",");
        key = k;
    }
    hasher.update(b"}");
    ancestors.pop();
    Ok(())
}

fn hash_value_pairs(
    vm: &mut Vm,
    val: Value,
    ancestors: &mut Vec<TableId>,
    hasher: &mut Sha256,
) -> Result<(), String> {
    match val {
        Value::Nil => hasher.update(b"N;"),
        Value::Boolean(b) => hasher.update(if b { b"B1;" } else { b"B0;" }),
        Value::Number(n) => {
            hasher.update(b"F");
            let bits = if n.is_nan() {
                0x7ff8_0000_0000_0000u64
            } else {
                n.to_bits()
            };
            hasher.update(&bits.to_le_bytes());
            hasher.update(b";");
        }
        Value::String(_) => {
            let bytes = vm.bytes(val).unwrap_or_default();
            hasher.update(format!("S{}:", bytes.len()).as_bytes());
            hasher.update(bytes);
            hasher.update(b";");
        }
        Value::Table(t) => hash_table_pairs(vm, t, ancestors, hasher)?,
        Value::Function(_) => hasher.update(b"Fn;"),
        Value::Userdata(_) => hasher.update(b"Ud;"),
        Value::Thread(_) => hasher.update(b"Th;"),
        Value::Cell(_) => hasher.update(b"Cl;"),
    }
    Ok(())
}

fn hash_table_sorted(
    vm: &mut Vm,
    tbl: TableId,
    ancestors: &mut Vec<TableId>,
    hasher: &mut Sha256,
) -> Result<(), String> {
    if let Some(pos) = ancestors.iter().position(|&t| t == tbl) {
        hasher.update(format!("C{pos};").as_bytes());
        return Ok(());
    }
    ancestors.push(tbl);
    let mut entries: Vec<(Vec<u8>, Value)> = Vec::new();
    let mut key = Value::Nil;
    while let Some((k, v)) = vm.raw_next(tbl, key).map_err(|_| "raw_next failed")? {
        entries.push((encode_sorted_key(vm, k), v));
        key = k;
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    hasher.update(b"T{");
    for (ek, v) in entries {
        hasher.update(&ek);
        hasher.update(b"=");
        hash_value_sorted(vm, v, ancestors, hasher)?;
        hasher.update(b",");
    }
    hasher.update(b"}");
    ancestors.pop();
    Ok(())
}

fn encode_sorted_key(vm: &Vm, val: Value) -> Vec<u8> {
    match val {
        Value::Boolean(b) => if b { b"B1;" } else { b"B0;" }.to_vec(),
        Value::Number(n) => format!("D{};", format_canonical_number(n)).into_bytes(),
        Value::String(_) => {
            let bytes = vm.bytes(val).unwrap_or_default();
            let mut out = format!("S{}:", bytes.len()).into_bytes();
            out.extend_from_slice(bytes);
            out.push(b';');
            out
        }
        Value::Function(_) => b"Fn;".to_vec(),
        Value::Table(_) => b"Tb;".to_vec(),
        Value::Userdata(_) => b"Ud;".to_vec(),
        Value::Thread(_) => b"Th;".to_vec(),
        Value::Nil | Value::Cell(_) => b"N;".to_vec(),
    }
}

fn hash_value_sorted(
    vm: &mut Vm,
    val: Value,
    ancestors: &mut Vec<TableId>,
    hasher: &mut Sha256,
) -> Result<(), String> {
    match val {
        Value::Nil => hasher.update(b"N;"),
        Value::Boolean(b) => hasher.update(if b { b"B1;" } else { b"B0;" }),
        Value::Number(n) => {
            hasher.update(format!("D{};", format_canonical_number(n)).as_bytes());
        }
        Value::String(_) => {
            let bytes = vm.bytes(val).unwrap_or_default();
            hasher.update(format!("S{}:", bytes.len()).as_bytes());
            hasher.update(bytes);
            hasher.update(b";");
        }
        Value::Table(t) => hash_table_sorted(vm, t, ancestors, hasher)?,
        Value::Function(_) => hasher.update(b"Fn;"),
        Value::Userdata(_) => hasher.update(b"Ud;"),
        Value::Thread(_) => hasher.update(b"Th;"),
        Value::Cell(_) => hasher.update(b"Cl;"),
    }
    Ok(())
}

fn format_canonical_number(n: f64) -> String {
    if n == 0.0 {
        return "0".to_owned();
    }
    luagee::number::format(n)
}

fn check_golden(s: &RunSummary, check_fuel: bool) -> Result<(), String> {
    if !GOLDEN_RAW_PAIRS_SHA256.is_empty() && s.raw_pairs_sha256 != GOLDEN_RAW_PAIRS_SHA256 {
        return Err(format!(
            "golden raw_pairs_sha256 mismatch: got {}, expected {GOLDEN_RAW_PAIRS_SHA256}",
            s.raw_pairs_sha256
        ));
    }
    if !GOLDEN_SORTED_SHA256.is_empty() && s.sorted_sha256 != GOLDEN_SORTED_SHA256 {
        return Err(format!(
            "golden sorted_sha256 mismatch: got {}, expected {GOLDEN_SORTED_SHA256}",
            s.sorted_sha256
        ));
    }
    if !GOLDEN_EPHEMERON_SHA256.is_empty() && s.ephemeron_sha256 != GOLDEN_EPHEMERON_SHA256 {
        return Err(format!(
            "golden ephemeron_sha256 mismatch: got {}, expected {GOLDEN_EPHEMERON_SHA256}",
            s.ephemeron_sha256
        ));
    }
    if check_fuel && GOLDEN_FUEL != 0 && s.fuel_spent != GOLDEN_FUEL {
        return Err(format!(
            "golden fuel mismatch: got {}, expected {GOLDEN_FUEL}",
            s.fuel_spent
        ));
    }
    Ok(())
}

fn print_summary(label: &str, s: &RunSummary) {
    println!(
        "{label}: raw_pairs_sha256={} sorted_sha256={} ephemeron_sha256={} unmodified={} shimmed={} fuel={} peak_mem={} final_mem={} elapsed_ms={}",
        s.raw_pairs_sha256,
        s.sorted_sha256,
        s.ephemeron_sha256,
        s.modules_unmodified,
        s.modules_shimmed,
        s.fuel_spent,
        s.peak_memory,
        s.final_memory,
        s.elapsed_ms,
    );
}

fn parse_hash_key(s: &str) -> Result<[u64; 2], String> {
    let (a, b) = s
        .split_once(',')
        .ok_or_else(|| format!("--hash-key expects H0,H1, got {s:?}"))?;
    let parse = |part: &str| -> Result<u64, String> {
        let p = part.trim();
        if let Some(hex) = p.strip_prefix("0x").or_else(|| p.strip_prefix("0X")) {
            u64::from_str_radix(hex, 16).map_err(|e| format!("bad hex u64 {p:?}: {e}"))
        } else {
            p.parse::<u64>().map_err(|e| format!("bad u64 {p:?}: {e}"))
        }
    };
    Ok([parse(a)?, parse(b)?])
}

fn parse_gc_stress(s: &str) -> Result<GcStress, String> {
    match s {
        "off" | "none" => Ok(GcStress::Off),
        "incremental" => Ok(GcStress::Incremental),
        "full" => Ok(GcStress::Full),
        other => Err(format!(
            "unknown --gc-stress mode {other:?} (expected off|incremental|full)"
        )),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut hash_key = DEFAULT_HASH_A;
    let mut gc_stress = GcStress::Off;
    let mut verify_all = false;
    let mut benchmark = false;
    let mut positional = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--hash-key" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("faf_suite: missing value for --hash-key");
                    return ExitCode::FAILURE;
                };
                match parse_hash_key(val) {
                    Ok(k) => hash_key = k,
                    Err(e) => {
                        eprintln!("faf_suite: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            "--gc-stress" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("faf_suite: missing value for --gc-stress");
                    return ExitCode::FAILURE;
                };
                match parse_gc_stress(val) {
                    Ok(mode) => gc_stress = mode,
                    Err(e) => {
                        eprintln!("faf_suite: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            "--verify-all" => verify_all = true,
            "--bench" => benchmark = true,
            arg if arg.starts_with("--") => {
                eprintln!("faf_suite: unknown option {arg}");
                return ExitCode::FAILURE;
            }
            _ => positional.push(args[i].clone()),
        }
        i += 1;
    }

    if positional.len() != 1 || (verify_all && benchmark) {
        eprintln!(
            "usage: faf_suite [--hash-key H0,H1] [--gc-stress off|incremental|full] [--verify-all | --bench] <faf-dir>"
        );
        return ExitCode::FAILURE;
    }
    let root = Path::new(&positional[0]);

    if !verify_all {
        match run_faf(root, hash_key, gc_stress) {
            Ok(summary) => {
                let tag = if cfg!(target_os = "wasi") {
                    "wasm32-wasip1"
                } else {
                    "native"
                };
                print_summary(tag, &summary);
                if let Err(e) = check_golden(&summary, !benchmark && gc_stress == GcStress::Off) {
                    eprintln!("faf_suite: {e}");
                    return ExitCode::FAILURE;
                }
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("faf_suite: FAILED: {e}");
                return ExitCode::FAILURE;
            }
        }
    }

    let run_a = match run_faf(root, DEFAULT_HASH_A, GcStress::Off) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("faf_suite: seed A failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    print_summary("native-seed-A", &run_a);
    if let Err(e) = check_golden(&run_a, true) {
        eprintln!("faf_suite: seed A golden check failed: {e}");
        return ExitCode::FAILURE;
    }

    let run_b = match run_faf(root, DEFAULT_HASH_B, GcStress::Off) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("faf_suite: seed B failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    print_summary("native-seed-B", &run_b);

    if run_a.raw_pairs_sha256 != run_b.raw_pairs_sha256
        || run_a.sorted_sha256 != run_b.sorted_sha256
        || run_a.ephemeron_sha256 != run_b.ephemeron_sha256
    {
        eprintln!("faf_suite: HASH-KEY INDEPENDENCE FAILED");
        return ExitCode::FAILURE;
    }
    if run_a.fuel_spent != run_b.fuel_spent {
        eprintln!(
            "faf_suite: FUEL INDEPENDENCE FAILED: seed A {} != seed B {}",
            run_a.fuel_spent, run_b.fuel_spent
        );
        return ExitCode::FAILURE;
    }

    let run_gc = match run_faf(root, DEFAULT_HASH_A, GcStress::Incremental) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("faf_suite: GcStress::Incremental failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    print_summary("native-gc-stress-inc", &run_gc);

    if run_a.raw_pairs_sha256 != run_gc.raw_pairs_sha256
        || run_a.sorted_sha256 != run_gc.sorted_sha256
        || run_a.ephemeron_sha256 != run_gc.ephemeron_sha256
    {
        eprintln!("faf_suite: GC STRESS DETERMINISM FAILED");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

/// Pure-Rust FIPS 180-4 SHA-256 implementation (zero external crates).
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (&ki, &wi) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(ki)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        let pad_zeros = if self.buf_len <= 56 {
            56 - self.buf_len
        } else {
            120 - self.buf_len
        };
        let zeros = [0u8; 64];
        let mut left = pad_zeros;
        while left > 0 {
            let step = left.min(64);
            self.update(&zeros[..step]);
            left -= step;
        }
        self.update(&bit_len.to_be_bytes());

        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for word in self.state {
            for byte in word.to_be_bytes() {
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0f) as usize] as char);
            }
        }
        out
    }
}
