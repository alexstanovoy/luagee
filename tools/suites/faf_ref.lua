-- Reference C Lua / LuaJIT driver for the SupCom FAF core Lua suite.
-- Runs the exact same Moho prelude, Moho Lua 5.0->5.1 normalizer (only on the 6 Moho-syntax modules;
-- the 4 pure Lua 5.1 modules load byte-for-byte unmodified), module load order, and simulation workload
-- as `crates/luagee/examples/faf_suite.rs`, then emits the sorted canonical serialization of
-- `FAF_SIM_RESULT` on stdout (for `sha256sum`) and summary counts on stderr.
--
-- Usage:
--   luajit -joff tools/suites/faf_ref.lua <faf-dir>

local root = assert(arg[1], "usage: faf_ref.lua <faf-dir>")

-- LuaJIT 2.1 exposes `table.new` via `require("table.new")`; `luagee` exposes it directly on `table`.
if not table.new then
    local ok, tnew = pcall(require, "table.new")
    if ok and type(tnew) == "function" then
        table.new = tnew
    else
        table.new = function() return {} end
    end
end

local function read_file(path)
    local f = assert(io.open(path, "rb"), "cannot open " .. path)
    local data = f:read("*a")
    f:close()
    return data
end

local function long_bracket_open(src, pos)
    if src:byte(pos) ~= 91 then return nil end
    local j = pos + 1
    while src:byte(j) == 61 do j = j + 1 end
    if src:byte(j) == 91 then
        return j - pos - 1
    end
    return nil
end

local function find_long_bracket_close(src, i, eqs)
    local pat = "]" .. string.rep("=", eqs) .. "]"
    local _, e = src:find(pat, i, true)
    return e and (e + 1) or (#src + 1)
end

-- Exact mirror of `normalize_moho_lua50` in `crates/luagee/examples/faf_suite.rs`.
local function normalize_moho_lua50(src)
    local toks = {}
    local ntok = 0
    local function push_tok(kind, text)
        ntok = ntok + 1
        toks[ntok] = { kind, text }
    end

    local i = 1
    local n = #src
    while i <= n do
        local b = src:byte(i)
        if b == 34 or b == 39 then
            local start = i
            local quote = b
            i = i + 1
            while i <= n do
                local c = src:byte(i)
                i = i + 1
                if c == 92 and i <= n then
                    i = i + 1
                elseif c == quote then
                    break
                end
            end
            push_tok("O", src:sub(start, i - 1))
        elseif b == 91 then
            local eqs = long_bracket_open(src, i)
            if eqs then
                local e = find_long_bracket_close(src, i + 2 + eqs, eqs)
                push_tok("O", src:sub(i, e - 1))
                i = e
            else
                push_tok("O", "[")
                i = i + 1
            end
        elseif b == 45 and src:byte(i + 1) == 45 then
            local eqs = long_bracket_open(src, i + 2)
            if eqs then
                local e = find_long_bracket_close(src, i + 4 + eqs, eqs)
                push_tok("O", src:sub(i, e - 1))
                i = e
            else
                local nl = src:find("\n", i, true)
                local e = nl or (n + 1)
                push_tok("O", src:sub(i, e - 1))
                i = e
            end
        elseif b == 123 and src:byte(i + 1) == 38 then
            local s, e, h, a = src:find("^%{&(%d+)%s+&(%d+)%s*%}", i)
            if s then
                push_tok("O", "table.new(" .. a .. ", " .. h .. ")")
                i = e + 1
            else
                push_tok("O", "{")
                i = i + 1
            end
        elseif b == 46 and src:byte(i + 1) == 46 and src:byte(i + 2) == 46 then
            push_tok("O", "...")
            i = i + 3
        elseif (b >= 65 and b <= 90) or (b >= 97 and b <= 122) or b == 95 then
            local start = i
            while i <= n do
                local c = src:byte(i)
                if not ((c >= 65 and c <= 90) or (c >= 97 and c <= 122) or (c >= 48 and c <= 57) or c == 95) then
                    break
                end
                i = i + 1
            end
            push_tok("W", src:sub(start, i - 1))
        elseif b == 32 or b == 9 or b == 10 or b == 13 or b == 11 or b == 12 then
            local start = i
            while i <= n do
                local c = src:byte(i)
                if c ~= 32 and c ~= 9 and c ~= 10 and c ~= 13 and c ~= 11 and c ~= 12 then
                    break
                end
                i = i + 1
            end
            push_tok("O", src:sub(start, i - 1))
        else
            push_tok("O", string.char(b))
            i = i + 1
        end
    end

    local function is_trivia(t)
        if t[1] == "W" then return false end
        local s = t[2]
        return s:sub(1, 2) == "--" or s:match("^%s+$") ~= nil
    end
    local function is_word(t, w) return t[1] == "W" and t[2] == w end
    local function is_punct(t, p) return t[1] == "O" and t[2] == p end

    local out = {}
    local nout = 0
    local function emit(s)
        nout = nout + 1
        out[nout] = s
    end

    local idx = 1
    while idx <= ntok do
        if is_word(toks[idx], "function") then
            local j = idx + 1
            while j <= ntok and not is_punct(toks[j], "(") do
                j = j + 1
            end
            if j <= ntok and is_punct(toks[j], "(") then
                local k = j + 1
                local has_vararg = false
                while k <= ntok and not is_punct(toks[k], ")") do
                    if is_punct(toks[k], "...") then has_vararg = true end
                    k = k + 1
                end
                if k <= ntok and is_punct(toks[k], ")") and has_vararg then
                    for p = idx, k do emit(toks[p][2]) end
                    emit(" local arg = { n = select('#', ...), ... };")
                    idx = k + 1
                    goto continue
                end
            end
        end

        if is_word(toks[idx], "for") then
            local j = idx + 1
            local saw_in = nil
            while j <= ntok do
                if is_trivia(toks[j]) then
                    j = j + 1
                elseif is_punct(toks[j], "=") or is_word(toks[j], "do") then
                    break
                elseif is_word(toks[j], "in") then
                    saw_in = j
                    break
                else
                    j = j + 1
                end
            end
            if saw_in then
                local k = saw_in + 1
                local depth = 0
                local do_pos = nil
                while k <= ntok do
                    local tk = toks[k]
                    if is_punct(tk, "(") or is_punct(tk, "[") or is_punct(tk, "{") then
                        depth = depth + 1
                    elseif is_punct(tk, ")") or is_punct(tk, "]") or is_punct(tk, "}") then
                        depth = depth - 1
                    elseif depth == 0 and is_word(tk, "do") then
                        do_pos = k
                        break
                    end
                    k = k + 1
                end
                if do_pos then
                    for p = idx, saw_in do emit(toks[p][2]) end
                    emit(" __moho_iter(")
                    for p = saw_in + 1, do_pos - 1 do emit(toks[p][2]) end
                    emit(") ")
                    emit(toks[do_pos][2])
                    idx = do_pos + 1
                    goto continue
                end
            end
        end

        emit(toks[idx][2])
        idx = idx + 1
        ::continue::
    end
    return table.concat(out)
end

-- 1. Install identical Moho prelude.
math.mod = math.fmod
string.gfind = string.gmatch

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

-- 2. Load the exact same 10 upstream FAF modules in identical order.
local modules = {
    { "lua/system/utils.lua", true },
    { "lua/system/repr.lua", false },
    { "lua/system/dkson.lua", false },
    { "lua/system/class.lua", true },
    { "lua/system/trashbag.lua", true },
    { "lua/system/SingleEvent.lua", false },
    { "lua/system/MultiEvent.lua", false },
    { "lua/system/setutils.lua", true },
    { "lua/shared/Subject.lua", true },
    { "lua/shared/observable.lua", true },
}

local unmodified, shimmed = 0, 0
for _, m in ipairs(modules) do
    local rel, needs_shim = m[1], m[2]
    local raw = read_file(root .. "/" .. rel)
    local src = needs_shim and normalize_moho_lua50(raw) or raw
    if needs_shim then shimmed = shimmed + 1 else unmodified = unmodified + 1 end
    local fn = assert(loadstring(src, "@" .. rel))
    fn()
end

-- 3. Execute the exact same simulation workload.
local function normalize_repr(s)
    return (s:gsub("table: 0x%x+", "table: <ptr>"))
end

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
local DiamondChild = Class(LeftBranch, RightBranch) {}
local diamond_inst = DiamondChild()
assert(diamond_inst:tag() == "left" and diamond_inst.left_val == 20 and diamond_inst.right_val == 30)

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

    local e1 = u.Trash:Add(EffectHandle(wave * 10 + 1, "beam"))
    local e3 = u.Trash:Add(EffectHandle(wave * 10 + 3, "shield_glow"))
    anchored_effects[#anchored_effects + 1] = e1
    anchored_effects[#anchored_effects + 1] = e3
    do
        local e2 = u.Trash:Add(EffectHandle(wave * 10 + 2, "transient_spark"))
        local e4 = u.Trash:Add(EffectHandle(wave * 10 + 4, "transient_smoke"))
        assert(e2.id > 0 and e4.id > 0)
    end

    weak_k_meta[u] = { wave = wave, dps = w.dps, qx = math.floor(q_prod[1] * 10000), econ = u:EconomyScore() }

    local proj = HeavyShell()
    proj.id = wave
    weak_v_proj["p" .. wave] = proj
    if math.mod(wave, 3) == 0 then
        anchored_projectiles[#anchored_projectiles + 1] = proj
    end

    local mk = { tag = "mk" .. wave }
    local mv = { score = wave * 7 }
    weak_kv_memo[mk] = mv
    if math.mod(wave, 4) == 0 then
        anchored_memo_keys[#anchored_memo_keys + 1] = mk
        anchored_memo_vals[#anchored_memo_vals + 1] = mv
    end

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

    if math.mod(wave, 2) == 1 then
        live_units[#live_units + 1] = u
    else
        collectgarbage("collect")
        collectgarbage("collect")
        u:Destroy()
        assert(u.Trash:Empty())
        u:Destroy()
    end
end

subject:Unsubscribe("beta")
subject:Next({ kind = "final", id = 999 })

collectgarbage("collect")
collectgarbage("collect")

local weak_k_alive = table.getsize(weak_k_meta)
local weak_v_alive = table.getsize(weak_v_proj)
local weak_kv_alive = table.getsize(weak_kv_memo)
assert(weak_k_alive == 24, "expected 24 live units in weak_k_meta, got " .. weak_k_alive)
assert(weak_v_alive == 16, "expected 16 anchored projectiles in weak_v_proj, got " .. weak_v_alive)
assert(weak_kv_alive == 12, "expected 12 anchored kv pairs in weak_kv_memo, got " .. weak_kv_alive)

assert(#destroy_log == 48, "expected 48 rooted effects destroyed, got " .. #destroy_log)
for i = 1, #destroy_log do
    assert(not destroy_log[i]:find("transient_", 1, true), "transient effect survived TrashBag weak-v GC: " .. destroy_log[i])
end

local live_econ_sum = 0
local live_hp_sum = 0
for i = 1, #live_units do
    local u = live_units[i]
    local m = assert(weak_k_meta[u], "missing weak_k_meta for live unit " .. u.id)
    live_econ_sum = live_econ_sum + m.econ
    live_hp_sum = live_hp_sum + u.hp
end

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

io.stderr:write(string.format("unmodified=%d shimmed=%d\n", unmodified, shimmed))

-- 4. Emit sorted canonical serialization matching `faf_suite.rs`.
local function format_canonical_number(n)
    if n == 0 then return "0" end
    if n ~= n then return "nan" end
    if n == math.huge then return "inf" end
    if n == -math.huge then return "-inf" end
    return tostring(n)
end

local function encode_sorted_key(v)
    local t = type(v)
    if t == "boolean" then return v and "B1;" or "B0;"
    elseif t == "number" then return "D" .. format_canonical_number(v) .. ";"
    elseif t == "string" then return "S" .. #v .. ":" .. v .. ";"
    elseif t == "function" then return "Fn;"
    elseif t == "table" then return "Tb;"
    elseif t == "userdata" then return "Ud;"
    elseif t == "thread" then return "Th;"
    else return "N;"
    end
end

local out_buf = {}
local out_len = 0
local function emit(s)
    out_len = out_len + 1
    out_buf[out_len] = s
end

local serialize_table
local function serialize_value(v, ancestors)
    local t = type(v)
    if t == "nil" then emit("N;")
    elseif t == "boolean" then emit(v and "B1;" or "B0;")
    elseif t == "number" then emit("D" .. format_canonical_number(v) .. ";")
    elseif t == "string" then emit("S" .. #v .. ":" .. v .. ";")
    elseif t == "table" then serialize_table(v, ancestors)
    elseif t == "function" then emit("Fn;")
    elseif t == "userdata" then emit("Ud;")
    elseif t == "thread" then emit("Th;")
    end
end

serialize_table = function(tbl, ancestors)
    for idx = 1, #ancestors do
        if ancestors[idx] == tbl then
            emit("C" .. (idx - 1) .. ";")
            return
        end
    end
    ancestors[#ancestors + 1] = tbl
    local entries = {}
    local n = 0
    for k, v in pairs(tbl) do
        n = n + 1
        entries[n] = { encode_sorted_key(k), v }
    end
    table.sort(entries, function(a, b) return a[1] < b[1] end)
    emit("T{")
    for idx = 1, n do
        local e = entries[idx]
        emit(e[1])
        emit("=")
        serialize_value(e[2], ancestors)
        emit(",")
    end
    emit("}")
    ancestors[#ancestors] = nil
end

serialize_table(FAF_SIM_RESULT, {})
io.stdout:write(table.concat(out_buf))
