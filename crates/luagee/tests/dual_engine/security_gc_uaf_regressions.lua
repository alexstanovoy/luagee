-- expect: ok
-- contract: observes_gc
-- limits: memory=1048576
-- GC safety regressions: xpcall/table.foreach/load/require during GC, near-cap sweep churn,
-- dead coroutine cleanup, coroutine ping-pong during sweep, and swept arena refill.

-- 1. xpcall over native callback triggering GC before error.
local ok1, err1 = xpcall(
    table.foreach,
    function(e) return "caught:" .. tostring(e) end,
    { a = 1 },
    function()
        collectgarbage("collect")
        error("boom")
    end
)
assert(not ok1 and tostring(err1):find("caught:", 1, true) == 1 and tostring(err1):find("boom", 1, true) ~= nil)

-- 2. table.foreach deleting string key and triggering GC.
local ft = {}
ft["k" .. "ey_one"] = 1
ft["k" .. "ey_two"] = 2
local visited = 0
table.foreach(ft, function(k)
    visited = visited + 1
    ft[k] = nil
    k = nil
    collectgarbage("collect")
end)
assert(visited >= 1)

-- 3. load reader with numeric chunkname collecting mid-read.
local done = false
local lfn, lerr = load(function()
    if done then return nil end
    done = true
    collectgarbage("collect")
    return "return 42"
end, 123456789)
assert(lfn ~= nil, tostring(lerr))
assert(lfn() == 42)

-- 4. require with numeric name clearing preload & loaded then collecting.
package.preload[tostring(987654321)] = function(modname)
    package.loaded[modname] = nil
    package.preload[modname] = nil
    modname = nil
    collectgarbage("collect")
    return "ok"
end
assert(require(987654321) == "ok")

-- 4b. module() with option callback clearing every reference (package.loaded, _G, caller env)
--     and collecting before the second option callback receives the module table.
do
    local G = _G
    local seen_second = nil
    local run_mod
    run_mod = function()
        local function opt1(t)
            G.package.loaded["uaf_opt_mod"] = nil
            G["uaf_opt_mod"] = nil
            G.setfenv(run_mod, G)
            t = nil
            G.collectgarbage("collect")
            local churn = {}
            for i = 1, 64 do
                churn[i] = { dead_slot_refill = i }
            end
        end
        local function opt2(t)
            seen_second = t._NAME
            t.after_gc = 99
        end
        G.module("uaf_opt_mod", opt1, opt2)
    end
    run_mod()
    assert(seen_second == "uaf_opt_mod", "expected uaf_opt_mod, got " .. tostring(seen_second))
end

-- 4c. module() where __index / __newindex unroots the module table and collects mid-init.
do
    local G = _G
    local saved = nil
    local mt = {
        __index = function(t, k)
            G.package.loaded["uaf_meta_mod"] = nil
            t = nil
            G.collectgarbage("collect")
            local churn = {}
            for i = 1, 64 do
                churn[i] = { refill = i }
            end
            return nil
        end,
        __newindex = function(t, k, v)
            G.rawset(t, k, v)
            if k == "_M" then
                saved = t
                G.collectgarbage("collect")
            end
        end,
    }
    G.package.loaded["uaf_meta_mod"] = G.setmetatable({}, mt)
    local function run_meta_mod()
        G.module("uaf_meta_mod")
    end
    run_meta_mod()
    assert(saved ~= nil and G.rawget(saved, "_NAME") == "uaf_meta_mod")
end

-- 5. Near-cap live heap with incremental garbage churn.
local live = {}
local block = string.rep("x", 1024)
for i = 1, 240 do
    live[i] = block .. tostring(i)
end
for round = 1, 300 do
    local tmp = { a = round, b = round + 1, c = "g" .. tostring(round) }
    tmp[1] = "s" .. tostring(round) .. "payload_padding_bytes_here"
end
assert(#live == 240)
live = nil
collectgarbage("collect")

-- 6. Dead coroutine releases stack objects on error.
local dead_co = coroutine.create(function()
    local big = string.rep("z", 200000)
    error("boom")
    return big
end)
local ok_dc = coroutine.resume(dead_co)
assert(not ok_dc and coroutine.status(dead_co) == "dead")
collectgarbage("collect")

-- 7. Coroutine ping-pong during sweep and swept arena slot refill.
local function worker(depth)
    local a, b, c, d = 1, 2, 3, 4
    if depth > 0 then
        return worker(depth - 1)
    end
    for i = 1, 30 do
        coroutine.yield(a + b + c + d + i)
    end
end
local cos = {}
for i = 1, 20 do
    cos[i] = coroutine.create(function() worker(12) end)
end
local sum = 0
for _ = 1, 30 do
    for i = 1, #cos do
        local ok, v = coroutine.resume(cos[i])
        assert(ok)
        sum = sum + v
    end
end

local cells = {}
for i = 1, 400 do
    local x = i
    cells[i] = function() return x end
end
local keep = {}
for i = 1, 600 do keep[i] = {} end
for i = 1, 600, 2 do keep[i] = nil end
collectgarbage("collect")
for _ = 1, 30 do
    for i = 1, 600, 2 do keep[i] = {} end
    for i = 1, 600, 2 do keep[i] = nil end
end
assert(cells[400]() == 400)

print("security_gc_uaf_regressions", visited, sum, #cells)
