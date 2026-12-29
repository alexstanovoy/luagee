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

print("EDGE_MODULE_RELOAD_OPEN_OK", old.n, mid.n, newer.n, seen_loop[5].n, s1.n, s2.n, ok_tn, hijacked, ok_sb)
