-- Reference C Lua / LuaJIT driver for the Factorio data-stage suite.
-- Runs the exact same prelude, Lua 5.2->5.1 call-newline shim, loader, and data stages as
-- `crates/luagee/examples/factorio_suite.rs`, then emits the sorted canonical serialization of `data.raw`
-- on stdout (for `sha256sum`) and summary counts on stderr.
--
-- Usage:
--   luajit -joff tools/suites/factorio_ref.lua <factorio-data-dir> <serpent.lua>

local root = assert(arg[1], "usage: factorio_ref.lua <factorio-data-dir> <serpent.lua>")
local serpent_path = assert(arg[2], "usage: factorio_ref.lua <factorio-data-dir> <serpent.lua>")

local function read_file(path)
    local f = io.open(path, "rb")
    if not f then
        return nil
    end
    local data = f:read("*a")
    f:close()
    return data
end

local KEYWORDS = {
    ["and"] = true, ["break"] = true, ["do"] = true, ["else"] = true, ["elseif"] = true,
    ["end"] = true, ["false"] = true, ["for"] = true, ["function"] = true, ["goto"] = true,
    ["if"] = true, ["in"] = true, ["local"] = true, ["nil"] = true, ["not"] = true,
    ["or"] = true, ["repeat"] = true, ["return"] = true, ["then"] = true, ["true"] = true,
    ["until"] = true, ["while"] = true,
}

local function long_bracket_open(src, pos)
    if src:byte(pos) ~= 91 then return nil end -- '['
    local j = pos + 1
    while src:byte(j) == 61 do j = j + 1 end -- '='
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

-- Exact mirror of `normalize_lua52_call_newlines` in `crates/luagee/examples/factorio_suite.rs`.
local function normalize_lua52_call_newlines(src)
    local chunks = {}
    local n = #src
    local i = 1
    local callable_idx = nil
    local callable_nl = false

    local function push(s)
        chunks[#chunks + 1] = s
    end

    while i <= n do
        local b = src:byte(i)
        if b == 34 or b == 39 then -- '"' or '\''
            local start = i
            local quote = b
            i = i + 1
            while i <= n do
                local c = src:byte(i)
                i = i + 1
                if c == 92 and i <= n then -- '\\'
                    i = i + 1
                elseif c == quote then
                    break
                end
            end
            push(src:sub(start, i - 1))
            callable_idx = nil
        elseif b == 91 then -- '['
            local eqs = long_bracket_open(src, i)
            if eqs then
                local end_pos = find_long_bracket_close(src, i + 2 + eqs, eqs)
                push(src:sub(i, end_pos - 1))
                i = end_pos
                callable_idx = nil
            else
                push("[")
                i = i + 1
                callable_idx = nil
            end
        elseif b == 45 and src:byte(i + 1) == 45 then -- '--'
            local eqs = long_bracket_open(src, i + 2)
            if eqs then
                local end_pos = find_long_bracket_close(src, i + 4 + eqs, eqs)
                local seg = src:sub(i, end_pos - 1)
                if callable_idx and seg:find("\n", 1, true) then
                    callable_nl = true
                end
                push(seg)
                i = end_pos
            else
                local nl = src:find("\n", i, true)
                local end_pos = nl or (n + 1)
                push(src:sub(i, end_pos - 1))
                i = end_pos
            end
        elseif b == 32 or b == 9 or b == 13 or b == 10 or b == 11 or b == 12 then
            local start = i
            while i <= n do
                local c = src:byte(i)
                if c == 10 and callable_idx then
                    callable_nl = true
                end
                if c ~= 32 and c ~= 9 and c ~= 13 and c ~= 10 and c ~= 11 and c ~= 12 then
                    break
                end
                i = i + 1
            end
            push(src:sub(start, i - 1))
        elseif b == 40 then -- '('
            if callable_idx and callable_nl then
                chunks[callable_idx] = chunks[callable_idx] .. "("
            else
                push("(")
            end
            callable_idx = nil
            i = i + 1
        elseif (b >= 65 and b <= 90) or (b >= 97 and b <= 122) or b == 95 then
            local start = i
            while i <= n do
                local c = src:byte(i)
                if not ((c >= 65 and c <= 90) or (c >= 97 and c <= 122) or (c >= 48 and c <= 57) or c == 95) then
                    break
                end
                i = i + 1
            end
            local word = src:sub(start, i - 1)
            push(word)
            if not KEYWORDS[word] then
                callable_idx = #chunks
                callable_nl = false
            else
                callable_idx = nil
            end
        else
            push(string.char(b))
            if b == 41 or b == 93 then -- ')' or ']'
                callable_idx = #chunks
                callable_nl = false
            else
                callable_idx = nil
            end
            i = i + 1
        end
    end
    return table.concat(chunks)
end

local current_mod = "core"
local loaded_modules = {}
local files_loaded = {}
local stubs_synthesized = {}

local SPRITE_STUB = "return { width = 64, height = 64, shift = {0, 0}, line_length = 8, frames = 64 }\n"
local EMPTY_STUB = "return {}\n"

local function resolve_module(raw)
    local norm = raw:gsub("%.", "/")
    local explicit_mod, rest = norm:match("^__([a-z]+)__/(.+)$")
    local candidates = {}
    if explicit_mod then
        candidates[1] = explicit_mod .. "/" .. rest .. ".lua"
    else
        candidates[1] = current_mod .. "/" .. norm .. ".lua"
        candidates[2] = "core/lualib/" .. norm .. ".lua"
        candidates[3] = "core/" .. norm .. ".lua"
    end
    for _, rel in ipairs(candidates) do
        local src = read_file(root .. "/" .. rel)
        if src then
            files_loaded[rel] = true
            return rel, normalize_lua52_call_newlines(src)
        end
    end
    if norm:find("/graphics/", 1, true) or norm:sub(1, 9) == "graphics/" then
        stubs_synthesized[norm] = true
        return norm, SPRITE_STUB
    end
    if norm:find("/menu-simulations/", 1, true) or norm:sub(1, 17) == "menu-simulations/" then
        stubs_synthesized[norm] = true
        return norm, EMPTY_STUB
    end
    error("module '" .. raw .. "' not found")
end

function require(name)
    local cached = loaded_modules[name]
    if cached ~= nil then
        return cached
    end
    local chunk_name, src = resolve_module(name)
    local fn, err = loadstring(src, "@" .. chunk_name)
    if not fn then
        error("error loading module '" .. name .. "': " .. tostring(err))
    end
    local res = fn(name)
    if res == nil then
        res = true
    end
    loaded_modules[name] = res
    return res
end

-- 1. Load pinned serpent.lua
serpent = assert(loadstring(assert(read_file(serpent_path)), "@serpent.lua"))()

-- 2. Install identical Factorio data-stage host prelude
mods = { base = "2.1.26" }
feature_flags = {
    quality = false,
    rail_bridges = false,
    space_travel = false,
    spoiling = false,
    freezing = false,
    segmented_units = false,
    expansion_shaders = false,
}
function table_size(t)
    local count = 0
    for _ in pairs(t) do count = count + 1 end
    return count
end
function log(_) end

defines = {
    constant = { default_icon_size = 64 },
    direction = {
        north = 0, northnortheast = 1, northeast = 2, eastnortheast = 3,
        east = 4, eastsoutheast = 5, southeast = 6, southsoutheast = 7,
        south = 8, southsouthwest = 9, southwest = 10, westsouthwest = 11,
        west = 12, westnorthwest = 13, northwest = 14, northnorthwest = 15,
    },
    build_check_type = { script = 0, manual = 1, manual_ghost = 2, script_ghost = 3, blueprint_ghost = 4, ghost_revive = 5 },
    build_mode = { normal = 0, forced = 1, superforced = 2 },
    command = { attack = 1, go_to_location = 2, compound = 3, group = 4, attack_area = 5, wander = 6, flee = 8, stop = 9, build_base = 7 },
    controllers = { ghost = 0, character = 1, god = 2, editor = 4, cutscene = 6, spectator = 5, remote = 7 },
    events = { on_tick = 0, on_gui_click = 1, on_research_finished = 2, on_rocket_launched = 3, on_entity_renamed = 4, on_space_platform_changed_state = 5 },
    input_method = { keyboard_and_mouse = 0, game_controller = 1 },
    inventory = {
        fuel = 1, burnt_result = 6, chest = 1, furnace_source = 2, furnace_result = 3, furnace_modules = 4,
        character_main = 1, character_guns = 3, character_ammo = 4, character_armor = 5, character_vehicle = 7, character_trash = 8,
        god_main = 2, editor_main = 1, editor_guns = 3, editor_ammo = 4, editor_armor = 5,
        roboport_robot = 1, roboport_material = 2, robot_cargo = 1, robot_repair = 2,
        assembling_machine_input = 2, assembling_machine_output = 3, assembling_machine_modules = 4,
        crafter_input = 2, crafter_output = 3, crafter_modules = 4, lab_input = 2, lab_modules = 3,
        mining_drill_modules = 2, item_main = 1, rocket_silo_rocket = 5, rocket_silo_result = 6,
        car_trunk = 2, car_ammo = 3, cargo_wagon = 1, turret_ammo = 1, beacon_modules = 1,
        character_corpse = 1, artillery_turret_ammo = 1, artillery_wagon_ammo = 1,
    },
    logistic_member_index = {
        logistic_container = 0, vehicle_storage = 1, character_requester = 0,
        character_storage = 1, character_provider = 2, generic_on_off_behavior = 0, circuit_network = 1,
    },
    shooting = { not_shooting = 0, shooting_enemies = 1, shooting_selected = 2 },
    wire_connector_id = {
        circuit_red = 1, circuit_green = 2, combinator_input_red = 1, combinator_input_green = 2,
        combinator_output_red = 3, combinator_output_green = 4, pole_copper = 5,
        power_switch_left_copper = 5, power_switch_right_copper = 6,
    },
    prototypes = {},
}

local hierarchy = require("prototype-hierarchy")
local function collect_types(node, out)
    for name, child in pairs(node) do
        if name ~= "_abstract" and type(child) == "table" then
            if not child._abstract then out[name] = 0 end
            collect_types(child, out)
        end
    end
end
for top_name, subtree in pairs(hierarchy) do
    local bucket = {}
    if type(subtree) == "table" then
        if not subtree._abstract then bucket[top_name] = 0 end
        collect_types(subtree, bucket)
    end
    defines.prototypes[top_name] = bucket
end

-- 3. Execute Factorio data stages in official order
local stages = {
    { "core", "core/lualib/dataloader.lua", true },
    { "core", "core/data.lua", true },
    { "base", "base/data.lua", true },
    { "base", "base/data-updates.lua", true },
    { "base", "base/data-final-fixes.lua", false },
}

for _, st in ipairs(stages) do
    local mod_name, rel, required = st[1], st[2], st[3]
    local raw_src = read_file(root .. "/" .. rel)
    if not raw_src then
        if required then error("missing required stage: " .. rel) end
    else
        current_mod = mod_name
        if rel ~= "core/lualib/dataloader.lua" then
            loaded_modules = {}
        end
        files_loaded[rel] = true
        local fn = assert(loadstring(normalize_lua52_call_newlines(raw_src), "@" .. rel))
        fn()
    end
end

-- Canonicalize `data.raw.technology["fluid-handling"].effects`, which `base/data-updates.lua` appends
-- while iterating `pairs(data.raw.fluid)` (hash-ordered in C LuaJIT, insertion-ordered in luagee/Factorio).
local tech = data and data.raw and data.raw.technology and data.raw.technology["fluid-handling"]
if tech and tech.effects then
    table.sort(tech.effects, function(a, b)
        if a.type ~= b.type then return tostring(a.type) < tostring(b.type) end
        return tostring(a.recipe) < tostring(b.recipe)
    end)
end

-- 4. Count categories and prototypes and stream sorted canonical serialization to stdout
local categories, prototypes = 0, 0
for _, cat_tbl in pairs(data.raw) do
    categories = categories + 1
    if type(cat_tbl) == "table" then
        for _ in pairs(cat_tbl) do prototypes = prototypes + 1 end
    end
end

local file_count, stub_count = 0, 0
for _ in pairs(files_loaded) do file_count = file_count + 1 end
for _ in pairs(stubs_synthesized) do stub_count = stub_count + 1 end
io.stderr:write(string.format(
    "categories=%d prototypes=%d files=%d stubs=%d\n",
    categories, prototypes, file_count, stub_count
))

local function format_canonical_number(n)
    if n == 0 then return "0" end
    if n ~= n then return "nan" end
    if n == math.huge then return "inf" end
    if n == -math.huge then return "-inf" end
    return tostring(n)
end

local function encode_sorted_key(v)
    local t = type(v)
    if t == "boolean" then
        return v and "B1;" or "B0;"
    elseif t == "number" then
        return "D" .. format_canonical_number(v) .. ";"
    elseif t == "string" then
        return "S" .. #v .. ":" .. v .. ";"
    elseif t == "function" then
        return "Fn;"
    elseif t == "table" then
        return "Tb;"
    elseif t == "userdata" then
        return "Ud;"
    elseif t == "thread" then
        return "Th;"
    else
        return "N;"
    end
end

local out_buf = {}
local out_len = 0
local function emit(s)
    out_len = out_len + 1
    out_buf[out_len] = s
    if out_len >= 4096 then
        io.stdout:write(table.concat(out_buf))
        out_buf = {}
        out_len = 0
    end
end

local serialize_table
local function serialize_value(v, ancestors)
    local t = type(v)
    if t == "nil" then
        emit("N;")
    elseif t == "boolean" then
        emit(v and "B1;" or "B0;")
    elseif t == "number" then
        emit("D" .. format_canonical_number(v) .. ";")
    elseif t == "string" then
        emit("S" .. #v .. ":" .. v .. ";")
    elseif t == "table" then
        serialize_table(v, ancestors)
    elseif t == "function" then
        emit("Fn;")
    elseif t == "userdata" then
        emit("Ud;")
    elseif t == "thread" then
        emit("Th;")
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

serialize_table(data.raw, {})
if out_len > 0 then
    io.stdout:write(table.concat(out_buf))
end
