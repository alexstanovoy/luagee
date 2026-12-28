-- expect: ok
-- contract: in_contract
-- Deep coroutine semantics: nested resume/yield across pcall/xpcall, status transitions
-- (suspended/running/normal/dead), invalid resume errors, coroutine.wrap bubbling, and nil-hole varargs.

assert(coroutine.running() == nil)
assert(coroutine.isyieldable() == false)

-- 1. Nested 3-level coroutines verifying suspended / running / normal / dead statuses.
local statuses = {}
local co_a, co_b, co_c

co_c = coroutine.create(function(x)
    statuses[#statuses + 1] = "c_in:" .. coroutine.status(co_a) .. "/" .. coroutine.status(co_b) .. "/" .. coroutine.status(co_c)
    assert(coroutine.running() == co_c)
    assert(coroutine.isyieldable() == true)
    -- Cannot resume running or normal (ancestor) coroutines.
    local ok_self, err_self = coroutine.resume(co_c)
    assert(not ok_self and tostring(err_self):find("cannot resume running coroutine", 1, true) ~= nil)
    local ok_par, err_par = coroutine.resume(co_b)
    assert(not ok_par and tostring(err_par):find("cannot resume non-suspended coroutine", 1, true) ~= nil)
    local ok_anc, err_anc = coroutine.resume(co_a)
    assert(not ok_anc and tostring(err_anc):find("cannot resume non-suspended coroutine", 1, true) ~= nil)
    local y = coroutine.yield("from_c", x * 2)
    return "c_done", y + 1
end)

co_b = coroutine.create(function(x)
    statuses[#statuses + 1] = "b_pre:" .. coroutine.status(co_a) .. "/" .. coroutine.status(co_b) .. "/" .. coroutine.status(co_c)
    local ok1, tag1, val1 = coroutine.resume(co_c, x + 1)
    assert(ok1 and tag1 == "from_c" and val1 == (x + 1) * 2)
    statuses[#statuses + 1] = "b_mid:" .. coroutine.status(co_c)
    local from_a = coroutine.yield("from_b", val1 + 3)
    local ok2, tag2, val2 = coroutine.resume(co_c, from_a)
    assert(ok2 and tag2 == "c_done")
    statuses[#statuses + 1] = "b_post:" .. coroutine.status(co_c)
    return "b_done", val2 * 10
end)

co_a = coroutine.create(function(x)
    statuses[#statuses + 1] = "a_pre:" .. coroutine.status(co_a) .. "/" .. coroutine.status(co_b)
    local ok1, t1, v1 = coroutine.resume(co_b, x)
    assert(ok1 and t1 == "from_b")
    local feed = coroutine.yield("from_a", v1)
    local ok2, t2, v2 = coroutine.resume(co_b, feed)
    assert(ok2 and t2 == "b_done")
    return "a_done", v2
end)

assert(coroutine.status(co_a) == "suspended")
local ok1, r1, v1 = coroutine.resume(co_a, 5)
assert(ok1 and r1 == "from_a" and v1 == 15)
local ok2, r2, v2 = coroutine.resume(co_a, 20)
assert(ok2 and r2 == "a_done" and v2 == 210)
assert(coroutine.status(co_a) == "dead" and coroutine.status(co_b) == "dead" and coroutine.status(co_c) == "dead")

-- Resuming dead coroutine returns false + error message.
local ok_dead, err_dead = coroutine.resume(co_a)
assert(not ok_dead and tostring(err_dead):find("dead", 1, true) ~= nil)

-- 2. Nested resume/yield across pcall & xpcall with error handler inside coroutine.
local co_err = coroutine.create(function()
    assert(coroutine.isyieldable() == true)
    local ok_p, p1, p2 = pcall(function()
        local a = coroutine.yield("in_pcall", 1)
        local ok_x, xr = xpcall(function()
            local b = coroutine.yield("in_xpcall", a + 10)
            error("boom_" .. b, 0)
        end, function(e)
            return "caught:" .. tostring(e)
        end)
        return ok_x, xr
    end)
    return ok_p, p1, p2
end)
local e1, et1, ev1 = coroutine.resume(co_err)
assert(e1 and et1 == "in_pcall" and ev1 == 1)
local e2, et2, ev2 = coroutine.resume(co_err, 7)
assert(e2 and et2 == "in_xpcall" and ev2 == 17)
local e3, pok, xok, xmsg = coroutine.resume(co_err, 99)
assert(e3 and pok == true and xok == false and xmsg == "caught:boom_99")

-- 3. Uncaught error kills coroutine cleanly and is non-resumable afterward.
local co_die = coroutine.create(function()
    coroutine.yield("alive")
    error("fatal_coro", 0)
end)
assert(select(2, coroutine.resume(co_die)) == "alive")
local ok_f, msg_f = coroutine.resume(co_die)
assert(not ok_f and msg_f == "fatal_coro" and coroutine.status(co_die) == "dead")
local ok_f2, msg_f2 = coroutine.resume(co_die)
assert(not ok_f2 and tostring(msg_f2):find("dead", 1, true) ~= nil)

-- 4. coroutine.wrap multi-values, nil-hole preservation, error propagation, and dead wrap.
local w = coroutine.wrap(function(a, b, c)
    local n1 = select("#", coroutine.yield(nil, a, nil, b, nil))
    if c then error("wrap_boom", 0) end
    return n1, nil, 42, nil
end)
local function pack(...)
    return select("#", ...), { ... }
end
local wn, wt = pack(w(10, 20, false))
assert(wn == 5 and wt[1] == nil and wt[2] == 10 and wt[3] == nil and wt[4] == 20 and wt[5] == nil)
local wn2, wt2 = pack(w(nil, "x", nil))
assert(wn2 == 4 and wt2[1] == 3 and wt2[2] == nil and wt2[3] == 42 and wt2[4] == nil)
local ok_wdead, err_wdead = pcall(w)
assert(not ok_wdead and tostring(err_wdead):find("dead", 1, true) ~= nil)

local w_err = coroutine.wrap(function()
    coroutine.yield("step")
    error("wrap_fail")
end)
assert(w_err() == "step")
local ok_we, err_we = pcall(w_err)
assert(not ok_we and tostring(err_we):find("wrap_fail", 1, true) ~= nil)

print("edge_coroutines_deep", table.concat(statuses, "|"), v2, xmsg)
