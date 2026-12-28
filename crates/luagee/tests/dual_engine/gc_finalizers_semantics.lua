-- expect: ok
-- contract: observes_gc
-- Deterministic userdata __gc finalizers: LIFO order, resurrection once, weak-table interaction,
-- newproxy validation & protected metatable, __gc errors, live lookup, and yield rejection.

-- 1. LIFO finalization order across 32 proxies.
local order = {}
do
    local tmp = {}
    for i = 1, 32 do
        local p = newproxy(true)
        getmetatable(p).__gc = function()
            order[#order + 1] = i
        end
        tmp[i] = p
    end
end
collectgarbage("collect")
assert(#order == 32)
for i = 1, 32 do
    assert(order[i] == 33 - i, "expected LIFO at " .. i)
end

-- 2. Resurrection runs __gc exactly once and clears finalized userdata from weak values.
local resurrected = nil
local gc_runs = 0
local wv = setmetatable({}, { __mode = "v" })
do
    local p = newproxy(true)
    getmetatable(p).__gc = function(self)
        gc_runs = gc_runs + 1
        resurrected = self
    end
    wv.u = p
end
collectgarbage("collect")
assert(gc_runs == 1 and resurrected ~= nil and wv.u == nil)
resurrected = nil
collectgarbage("collect")
assert(gc_runs == 1)

-- 3. Weak keys keep entry alive until finalizer finishes; cleared on subsequent GC.
local wk = setmetatable({}, { __mode = "k" })
local seen_in_gc = nil
do
    local p = newproxy(true)
    wk[p] = "associated"
    getmetatable(p).__gc = function(self)
        seen_in_gc = wk[self]
    end
end
collectgarbage("collect")
assert(seen_in_gc == "associated")
collectgarbage("collect")
assert(next(wk) == nil)

-- 4. newproxy validation & shared metatable copy.
local p_plain = newproxy(false)
assert(getmetatable(p_plain) == nil)
local p_base = newproxy(true)
getmetatable(p_base).tag = "shared"
local p_copy = newproxy(p_base)
assert(getmetatable(p_copy) == getmetatable(p_base) and getmetatable(p_copy).tag == "shared")
assert(not pcall(newproxy, 123))
assert(not pcall(newproxy, {}))

-- 5. Live __gc lookup (changing __gc before collection uses new function) and yield rejection in __gc.
local live_ran = 0
local yield_rejected = false
do
    local p1 = newproxy(true)
    local mt1 = getmetatable(p1)
    mt1.__gc = function() live_ran = 1 end
    mt1.__gc = function() live_ran = 2 end

    local p2 = newproxy(true)
    getmetatable(p2).__gc = function()
        local ok = pcall(coroutine.yield)
        if not ok then yield_rejected = true end
    end
end
local co = coroutine.create(function()
    collectgarbage("collect")
    return "done"
end)
local ok_co, res_co = coroutine.resume(co)
assert(ok_co and res_co == "done" and live_ran == 2 and yield_rejected)

print("gc_finalizers_semantics", #order, gc_runs, seen_in_gc, live_ran)
