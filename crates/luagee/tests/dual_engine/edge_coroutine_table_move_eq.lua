-- expect: ok
-- contract: in_contract
-- Regression: inside a coroutine, AOT's suspendable table.move must validate
-- arguments 1..4 and only invoke __eq(dst, src) when last >= first and
-- target is in (first, last] (and src ~= dst by raw identity), matching the
-- interpreter and synchronous AOT path.

local eq_calls = 0
local eq_result = false
local eq_yield = false

local mt = {
    __eq = function(a, b)
        eq_calls = eq_calls + 1
        if eq_yield then
            coroutine.yield("eq_yield_" .. eq_calls)
        end
        return eq_result
    end,
}

local function run_co(fn)
    local co = coroutine.create(fn)
    local yields = {}
    while true do
        local ok, a, b = coroutine.resume(co)
        assert(ok, "coroutine failed: " .. tostring(a))
        if coroutine.status(co) == "dead" then
            return a, yields
        end
        yields[#yields + 1] = a
    end
end

local res, yields = run_co(function()
    local src = setmetatable({ 10, 20, 30, 40 }, mt)
    local dst = setmetatable({ 0, 0, 0, 0 }, mt)

    -- 1. Non-overlapping target <= first: must NOT call __eq.
    table.move(src, 1, 3, 1, dst)
    assert(eq_calls == 0, "target == first must not call __eq")
    assert(dst[1] == 10 and dst[2] == 20 and dst[3] == 30)

    -- 2. Empty range (last < first): must NOT call __eq.
    table.move(src, 5, 2, 3, dst)
    assert(eq_calls == 0, "empty range must not call __eq")

    -- 3. Non-overlapping target > last: must NOT call __eq.
    table.move(src, 1, 3, 4, dst)
    assert(eq_calls == 0, "target > last must not call __eq")
    assert(dst[4] == 10 and dst[5] == 20 and dst[6] == 30)

    -- 4. Invalid control arguments must error BEFORE calling __eq.
    local ok_bad, err_bad = pcall(table.move, src, "bad", 3, 2, dst)
    assert(not ok_bad and tostring(err_bad):find("bad argument #2", 1, true) ~= nil)
    assert(eq_calls == 0, "invalid arg #2 must not call __eq")

    local ok_bad3, err_bad3 = pcall(table.move, src, 1, "bad", 2, dst)
    assert(not ok_bad3 and tostring(err_bad3):find("bad argument #3", 1, true) ~= nil)
    assert(eq_calls == 0, "invalid arg #3 must not call __eq")

    local ok_bad4, err_bad4 = pcall(table.move, src, 1, 3, "bad", dst)
    assert(not ok_bad4 and tostring(err_bad4):find("bad argument #4", 1, true) ~= nil)
    assert(eq_calls == 0, "invalid arg #4 must not call __eq")

    -- 5. Same table overlapping range: raw identity is true, must NOT call __eq.
    local same = setmetatable({ 1, 2, 3, 4 }, mt)
    table.move(same, 1, 3, 2, same)
    assert(eq_calls == 0, "same table must not call __eq")
    assert(same[1] == 1 and same[2] == 1 and same[3] == 2 and same[4] == 3)

    -- 6. Distinct tables with overlapping range (first < target <= last): MUST call __eq once,
    --    and support yielding inside __eq.
    eq_yield = true
    eq_result = false
    local dst2 = setmetatable({ 0, 0, 0, 0 }, mt)
    table.move(src, 1, 3, 2, dst2)
    assert(eq_calls == 1, "overlapping distinct tables must call __eq once")
    assert(dst2[2] == 10 and dst2[3] == 20 and dst2[4] == 30)

    -- 7. Overlapping range with numeric string control args must charge coercion fuel once (0% fuel drift).
    local dst3 = setmetatable({ 0, 0, 0, 0 }, mt)
    eq_yield = false
    table.move(src, "1", "3", "2", dst3)
    assert(eq_calls == 2)
    assert(dst3[2] == 10 and dst3[3] == 20 and dst3[4] == 30)

    -- 8. Overlapping range with NaN __eq handler: distinct metatables copy forward without error;
    --    shared metatable invokes the handler directly (PUC 5.1.5 / LuaJIT) and errors.
    local ns = setmetatable({ 7, 8, 9 }, { __eq = 0 / 0 })
    local nd = setmetatable({ 0, 0, 0, 0 }, { __eq = 0 / 0 })
    table.move(ns, 1, 3, 2, nd)
    assert(nd[2] == 7 and nd[3] == 8 and nd[4] == 9)

    local nan_mt = { __eq = 0 / 0 }
    local ns_shared = setmetatable({ 7, 8, 9 }, nan_mt)
    local nd_shared = setmetatable({ 0, 0, 0, 0 }, nan_mt)
    local ok_shared, err_shared = pcall(table.move, ns_shared, 1, 3, 2, nd_shared)
    assert(not ok_shared and tostring(err_shared):find("attempt to call a number value", 1, true) ~= nil)

    return "DONE"
end)

assert(res == "DONE")
assert(#yields == 1 and yields[1] == "eq_yield_1")
print("EDGE_COROUTINE_TABLE_MOVE_EQ_OK", res, eq_calls, yields[1])
