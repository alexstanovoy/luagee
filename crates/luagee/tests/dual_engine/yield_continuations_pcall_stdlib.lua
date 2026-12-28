-- expect: ok
-- contract: in_contract
-- Resumable coroutine.yield across nested pcall/xpcall and stdlib callbacks
-- (tostring, table.sort, string.gsub, table.foreach, table.foreachi, table.move).

local function drain(co, init)
    local log = {}
    local v = init
    while true do
        local ok, a, b = coroutine.resume(co, v)
        assert(ok, tostring(a))
        if coroutine.status(co) == "dead" then
            return a, b, log
        end
        log[#log + 1] = tostring(a)
        v = b
    end
end

-- 1. Nested pcall/xpcall yields and error recovery.
local co_p = coroutine.create(function()
    local ok1, r1 = pcall(function()
        local x = coroutine.yield("p1", 10)
        local ok2, r2 = xpcall(function()
            local y = coroutine.yield("xp1", 20)
            if y == 20 then error("inner_err", 0) end
            return y
        end, function(e)
            return "handled:" .. e
        end)
        return x, ok2, r2
    end)
    return ok1, r1
end)
local p_ok, p_r1, p_log = drain(co_p)
assert(p_ok == true and p_r1 == 10 and table.concat(p_log, ",") == "p1,xp1")

-- 2. tostring metamethod yielding & multi-result forwarding through pcall.
local ts_obj = setmetatable({}, {
    __tostring = function()
        local s = coroutine.yield("ts", "CUSTOM")
        return s, "extra_ignored_by_caller"
    end,
})
local co_ts = coroutine.create(function()
    return pcall(tostring, ts_obj)
end)
local ok_t1, y_t1 = coroutine.resume(co_ts)
assert(ok_t1 and y_t1 == "ts")
local ok_t2, pok_t, res_t, extra_t = coroutine.resume(co_ts, "CUSTOM")
assert(ok_t2 and pok_t == true and res_t == "CUSTOM" and extra_t == "extra_ignored_by_caller")

-- 3. table.sort yielding in comparator.
local co_sort = coroutine.create(function()
    local t = { 5, 1, 4, 2, 3 }
    table.sort(t, function(a, b)
        return coroutine.yield("cmp", a < b)
    end)
    return table.concat(t, ",")
end)
local sorted, _, sort_log = drain(co_sort)
assert(sorted == "1,2,3,4,5" and #sort_log > 0)

-- 4. string.gsub yielding in callback (including empty matches).
local co_gsub = coroutine.create(function()
    local out, cnt = string.gsub("a1b2c3", "%a", function(ch)
        return coroutine.yield("gsub:" .. ch, ch:upper())
    end)
    return out, cnt
end)
local gsub_out, gsub_cnt, gsub_log = drain(co_gsub)
assert(gsub_out == "A1B2C3" and gsub_cnt == 3 and table.concat(gsub_log, ",") == "gsub:a,gsub:b,gsub:c")

-- 5. table.foreach and table.foreachi yielding in callback.
local co_fe = coroutine.create(function()
    local sum_i = 0
    table.foreachi({ 10, 20, 30 }, function(i, v)
        sum_i = sum_i + coroutine.yield("fi:" .. i, v)
    end)
    local sum_h = 0
    table.foreach({ a = 1, b = 2, c = 3 }, function(k, v)
        sum_h = sum_h + coroutine.yield("fh:" .. k, v)
    end)
    return sum_i, sum_h
end)
local fe_i, fe_h, fe_log = drain(co_fe)
assert(fe_i == 60 and fe_h == 6 and #fe_log == 6)

-- 6. table.move yielding through __eq overlap check.
local co_mv = coroutine.create(function()
    local eq_mt = {
        __eq = function(a, b)
            return coroutine.yield("mv_eq:" .. a[1] .. ":" .. b[1], false)
        end,
    }
    local src = setmetatable({ 10, 20, 30 }, eq_mt)
    local dst = setmetatable({ 1, 2, 3, 4 }, eq_mt)
    local ret = table.move(src, 1, 3, 2, dst)
    assert(ret == dst)
    return dst[1] + dst[2] + dst[3] + dst[4]
end)
local mv_sum, _, mv_log = drain(co_mv)
assert(mv_sum == 61 and table.concat(mv_log, ",") == "mv_eq:1:10")

print("yield_continuations_pcall_stdlib", sorted, gsub_out, fe_i, fe_h, mv_sum)
