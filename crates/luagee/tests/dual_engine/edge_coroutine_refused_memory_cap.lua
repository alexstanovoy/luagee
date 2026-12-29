-- expect: ok
-- contract: observes_gc
-- limits: memory=16777216
-- Regression: refusing suspended deep coroutines for stack overflow while
-- retaining references to the dead coroutine objects must immediately drop
-- their suspended future bodies rather than leaking uncounted heap memory past
-- Limits::memory.

local yield = coroutine.yield

local function deep(n)
    if n == 0 then
        yield()
        return 0
    end
    return 1 + deep(n - 1)
end

local keep = {}
local total = 0

local function refuse(from, to, n)
    if n == 0 then
        local r = 0
        for i = from, to do
            local ok, err = coroutine.resume(keep[i])
            assert(not ok and tostring(err):find("stack overflow", 1, true) ~= nil)
            assert(coroutine.status(keep[i]) == "dead")
            r = r + 1
        end
        return r
    end
    local v = refuse(from, to, n - 1)
    return v
end

for _ = 1, 20 do
    local first = #keep + 1
    for _ = 1, 4 do
        local co = coroutine.create(deep)
        assert(coroutine.resume(co, 1500))
        assert(coroutine.status(co) == "suspended")
        keep[#keep + 1] = co
    end
    total = total + refuse(first, #keep, 8800)
    collectgarbage("collect")
end

assert(total == 80 and #keep == 80)
assert(collectgarbage("count") < 16384)
print("EDGE_COROUTINE_REFUSED_MEMORY_CAP_OK", total, #keep, coroutine.status(keep[1]))
