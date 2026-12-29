-- expect: ok
-- contract: in_contract
-- Regression: in open mode, dynamically loaded code clearing package.loaded[m]
-- (to nil or false) must force subsequent requires of a statically run-once
-- module to execute fresh without reusing fixed tables, slots, or upvalues.

-- 1. Single compiled require("cfg_single") site cleared by loadstring (nil then false).
local App = {}
App.__index = App
function App:config()
    local c = require("cfg_single")
    return c
end
function App:run(command)
    return assert(loadstring(command .. " --" .. tostring(1)))()
end

local app = setmetatable({}, App)
local old = app:config()
assert(old.push("x") == 1 and old.push("y") == 2)

app:run("package.loaded['cfg_single'] = nil")
local mid = app:config()
assert(not rawequal(old, mid) and old.n == 1 and mid.n == 2 and mid.push("z") == 1)

app:run("package.loaded['cfg_single'] = false")
local newer = app:config()
assert(not rawequal(newer, mid) and not rawequal(newer, old))
assert(newer.n == 3 and mid.n == 2 and old.n == 1)
assert(newer.push("z") == 1 and mid.push("z") == 2 and old.push("z") == 3)

-- 2. Single require("cfg_loop") inside a loop cleared by loadstring across 5 passes.
local clear_loop = assert(loadstring("package.loaded.cfg_loop = nil --" .. tostring(1)))
local seen_loop = {}
for i = 1, 5 do
    local m = require("cfg_loop")
    for j = 1, i - 1 do
        assert(not rawequal(m, seen_loop[j]), "loop reload shared table at pass " .. i)
        assert(seen_loop[j].n == j, "earlier table mutated at pass " .. i)
    end
    assert(m.n == i and m.push(i) == 1)
    seen_loop[i] = m
    clear_loop()
end
assert(seen_loop[1].push("after") == 2 and seen_loop[5].push("after") == 2)

-- 3. Constant require("cfg_stale") hitting cache (leaving Op::Once unconsumed)
--    followed by loadstring clear and dynamic require(name).
local function get_stale()
    return require("cfg_stale")
end
local dyn_name = assert(loadstring("return 'cfg_stale' --" .. tostring(1)))()
local s1 = require(dyn_name)
assert(s1.n == 1 and s1.push(1) == 1)
assert(loadstring("package.loaded.other = nil --" .. tostring(1)))()
local same = get_stale()
assert(rawequal(same, s1))
assert(loadstring("package.loaded.cfg_stale = nil --" .. tostring(1)))()
local s2 = require(dyn_name)
assert(not rawequal(s2, s1) and s2.n == 2 and s1.n == 1)
assert(s2.push(1) == 1 and s1.push(1) == 2)

-- 4. Dynamically loaded code overriding/clearing built-in package.preload entries.
assert(loadstring('package.preload["table.new"] = function() error("disabled_open", 0) end --' .. tostring(1)))()
local ok_tn, err_tn = pcall(require, "table.new")
assert(not ok_tn and err_tn == "disabled_open")
assert(loadstring('package.preload["table.new"] = function() return "hijacked_open" end --' .. tostring(1)))()
local hijacked = require("table.new")
assert(type(hijacked) == "string" and hijacked == "hijacked_open")
assert(loadstring('package.preload["string.buffer"] = nil --' .. tostring(1)))()
local ok_sb, err_sb = pcall(require, "string.buffer")
assert(not ok_sb and tostring(err_sb):find("module 'string.buffer' not found", 1, true) ~= nil)

-- 5. Module first loaded under a dynamically loaded xpcall (direct require and compiled helper,
--    once and in a loop) must record its initial run so reloading after clearing package.loaded
--    never reuses fixed tables or upvalues.
local ok_xd, xd1 = assert(loadstring("return xpcall(require, debug.traceback, 'cfg_xp_direct') --" .. tostring(1)))()
assert(ok_xd and xd1.n == 1 and xd1.push(1) == 1 and xd1.push(2) == 2)
package.loaded.cfg_xp_direct = nil
local xd2 = require("cfg_xp_direct")
assert(not rawequal(xd1, xd2) and xd1.n == 1 and xd2.n == 2)
assert(xd2.push(1) == 1 and xd1.push(3) == 3)

local function get_xp_helper()
    local c = require("cfg_xp_helper")
    return c
end
G_get_xp_helper = get_xp_helper
local ok_xh, xh1 = assert(loadstring("return xpcall(G_get_xp_helper, debug.traceback) --" .. tostring(1)))()
assert(ok_xh and xh1.n == 1 and xh1.push("x") == 1 and xh1.push("y") == 2)
assert(loadstring("package.loaded['cfg_xp_helper'] = nil --" .. tostring(1)))()
local xh2 = get_xp_helper()
assert(not rawequal(xh1, xh2) and xh1.n == 1 and xh2.n == 2)
assert(xh2.push("z") == 1 and xh1.push("w") == 3)
assert(loadstring("package.loaded['cfg_xp_helper'] = false --" .. tostring(1)))()
local xh3 = get_xp_helper()
assert(not rawequal(xh3, xh2) and not rawequal(xh3, xh1))
assert(xh3.n == 3 and xh2.n == 2 and xh1.n == 1 and xh3.push("q") == 1)

local function get_xp_loop()
    return (require("cfg_xp_loop"))
end
G_get_xp_loop = get_xp_loop
local xp_seen = {}
for i = 1, 4 do
    local ok_l, m = assert(loadstring("return xpcall(G_get_xp_loop, debug.traceback) --" .. tostring(1)))()
    assert(ok_l and m.push(i) == 1)
    xp_seen[#xp_seen + 1] = m
    assert(loadstring("package.loaded['cfg_xp_loop'] = " .. (i % 2 == 0 and "nil" or "false") .. " --" .. tostring(1)))()
    if i % 2 == 0 then
        local m2 = get_xp_loop()
        assert(m2.push(1) == 1)
        xp_seen[#xp_seen + 1] = m2
        assert(loadstring("package.loaded['cfg_xp_loop'] = nil --" .. tostring(1)))()
    end
end
for i = 1, #xp_seen do
    assert(xp_seen[i].n == i, "xp loop n mismatch at " .. i)
    for j = 1, i - 1 do
        assert(not rawequal(xp_seen[i], xp_seen[j]), "xp loop shared table at " .. i .. "," .. j)
    end
    assert(xp_seen[i].push(0) == 2, "xp loop shared upvalue at " .. i)
end

print("EDGE_MODULE_RELOAD_OPEN_OK", old.n, mid.n, newer.n, seen_loop[5].n, s1.n, s2.n, ok_tn, hijacked, ok_sb, xd2.n, xh3.n, #xp_seen)
