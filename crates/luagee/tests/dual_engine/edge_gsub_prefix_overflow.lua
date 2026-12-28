-- expect: ok
-- limits: string_length=1048576
-- contract: in_contract
-- Caught string.gsub string-length overflow while copying the prefix before a match must spend exact fuel.

local s = "a" .. ("b"):rep(400000) .. "a"
local huge = ("c"):rep(800000)

-- 1. Synchronous string replacement overflowing during prefix copy.
local ok1, e1 = pcall(string.gsub, s, "a", huge)
assert(ok1 == false and tostring(e1):find("string length overflow", 1, true))

-- 2. Synchronous function replacement overflowing during prefix copy.
local ok2, e2 = pcall(string.gsub, s, "a", function() return huge end)
assert(ok2 == false and tostring(e2):find("string length overflow", 1, true))

-- 3. Resumable coroutine-yielding function replacement overflowing during prefix copy.
local function run_co(f)
    local co = coroutine.create(f)
    local r
    repeat
        r = { coroutine.resume(co) }
        assert(r[1] == true)
    until coroutine.status(co) == "dead"
    return unpack(r, 2)
end

local ok3, e3 = run_co(function()
    return pcall(string.gsub, s, "a", function()
        coroutine.yield()
        return huge
    end)
end)
assert(ok3 == false and tostring(e3):find("string length overflow", 1, true))

print("edge_gsub_prefix_overflow_ok", ok1, ok2, ok3)
