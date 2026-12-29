-- expect: ok
-- contract: observes_gc
-- Regression: killing an unstarted coroutine on resume stack overflow (before
-- start() has overwritten Thread::function with the guessed code size) must
-- not interpret the tagged Value::func bits as guessed bytes in empty_thread,
-- which otherwise corrupts Vm::debt (+844 TiB) and Account::aside (-844 TiB)
-- when round == 0, breaking collectgarbage("count") and fuel accounting.

local function probe_depth(n)
    if n <= 0 then
        return true
    end
    local r = probe_depth(n - 1)
    return r
end

-- Find exact max recursion depth that succeeds (without running GC first).
local lo, hi = 1, 10050
while lo < hi do
    local mid = math.floor((lo + hi + 1) / 2)
    local ok = pcall(probe_depth, mid)
    if ok then
        lo = mid
    else
        hi = mid - 1
    end
end
local max_depth = lo

local function resume_at_depth(n, co)
    if n <= 0 then
        local ok, err = coroutine.resume(co)
        -- Measure immediately before any return poll runs GC.
        local kb = collectgarbage("count")
        return ok, err, kb
    end
    local ok, err, kb = resume_at_depth(n - 1, co)
    return ok, err, kb
end

-- Start a coroutine nested one call deep before the 65535 collections so both Thread and
-- nested Code frames survive across a full 16-bit GC round wraparound.
local function inner_yield(x)
    coroutine.yield(x)
    return x + 1
end
local co_long = coroutine.create(function(x)
    return inner_yield(x)
end)
local ok_l1, v_l1 = coroutine.resume(co_long, 41)
assert(ok_l1 and v_l1 == 41)

-- Advance the GC cycle counter 65535 times so a 16-bit round counter starting at 1 wraps to 0.
for _ = 1, 65535 do
    collectgarbage("collect")
end

-- 1. Fresh unstarted coroutine resumed at max_depth when a 16-bit round counter would wrap to 0.
-- Wrapping in pcall matches probe_depth's exact frame count so resume_at_depth reaches
-- max_depth cleanly and coroutine.resume(co1) itself overflows when pushing co1's frame.
local co1 = coroutine.create(function()
    return 123
end)
local pok1, ok1, err1, kb_immed = pcall(resume_at_depth, max_depth, co1)
assert(pok1, "resume_at_depth itself must not overflow: " .. tostring(ok1))
assert(not ok1, "expected resume stack overflow")
assert(tostring(err1):find("stack overflow", 1, true) ~= nil, "unexpected err: " .. tostring(err1))
assert(coroutine.status(co1) == "dead")

-- Immediately after empty_thread(), memory accounting must remain sane (not ~844 GiB).
assert(
    kb_immed >= 0 and kb_immed < 65536,
    "corrupted immediate GC count after unstarted coroutine overflow: " .. tostring(kb_immed)
)
local kb1 = collectgarbage("count")
assert(kb1 >= 0 and kb1 < 65536, "corrupted GC count after unstarted coroutine overflow: " .. tostring(kb1))

-- Explicit collect must succeed without charging trillions of fuel.
collectgarbage("collect")
local kb2 = collectgarbage("count")
assert(kb2 >= 0 and kb2 < 65536, "corrupted GC count after collect: " .. tostring(kb2))

-- Finish the coroutine that survived across 65536 collects; memory accounting must stay exact.
local ok_l2, v_l2 = coroutine.resume(co_long)
assert(ok_l2 and v_l2 == 42 and coroutine.status(co_long) == "dead")
local kb_long = collectgarbage("count")
assert(kb_long >= 0 and kb_long < 65536, "corrupted GC count after long-lived coroutine: " .. tostring(kb_long))
collectgarbage("collect")

-- 2. Repeated unstarted coroutine overflows within the same GC round.
for i = 1, 5 do
    local co = coroutine.create(function()
        return i
    end)
    local pok, ok, err, kb = pcall(resume_at_depth, max_depth, co)
    assert(pok and not ok and tostring(err):find("stack overflow", 1, true) ~= nil)
    assert(kb >= 0 and kb < 65536, "corrupted GC count in loop: " .. tostring(kb))
    assert(coroutine.status(co) == "dead")
end
local kb3 = collectgarbage("count")
assert(kb3 >= 0 and kb3 < 65536, "corrupted GC count after repeated overflows: " .. tostring(kb3))
collectgarbage("collect")

print("EDGE_COROUTINE_OVERFLOW_ACCOUNTING_OK", coroutine.status(co1))
