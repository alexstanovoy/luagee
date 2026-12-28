-- expect: ok
-- contract: in_contract
-- getfenv / setfenv edge cases, per-coroutine environments, and mixed Lua/C/tail/foreachi/coroutine frames.

local getfenv, setfenv, assert, pcall, tostring, table, coroutine, loadstring, print =
    getfenv, setfenv, assert, pcall, tostring, table, coroutine, loadstring, print

local orig_G = getfenv(0)

-- Invalid level/function arguments.
local ok_nil, err_nil = pcall(setfenv, nil, {})
assert(not ok_nil and tostring(err_nil):find("number expected", 1, true) ~= nil)
assert(not pcall(setfenv, 0 / 0, { bad = true }) and getfenv(0) == orig_G)
assert(not pcall(setfenv, 1 / 0, { bad = true }) and getfenv(0) == orig_G)
assert(not pcall(getfenv, 0 / 0))

-- pcall(setfenv, 1, env) targets native pcall and must error.
local ok_ps, err_ps = pcall(setfenv, 1, { hijacked = true })
assert(not ok_ps and tostring(err_ps):find("cannot change environment", 1, true) ~= nil)
assert(getfenv(1) == orig_G)

-- pcall(getfenv, 1) returns _G, pcall(getfenv, 2) returns Lua caller's custom env.
local custom = { tag = "caller", pcall = pcall, getfenv = getfenv, setfenv = setfenv, assert = assert }
local function probe_caller()
    setfenv(1, custom)
    local ok1, g1 = pcall(getfenv, 1)
    local ok2, g2 = pcall(getfenv, 2)
    assert(ok1 and g1 == orig_G)
    assert(ok2 and g2 == custom)
end
probe_caller()

-- setfenv(0, t) inside a coroutine mutates only that coroutine's env, not main _G.
local co_env = {
    tag = "co_env",
    x = 777,
    getfenv = getfenv,
    setfenv = setfenv,
    print = print,
    loadstring = loadstring,
    coroutine = coroutine,
}
local co_env_test = coroutine.create(function()
    setfenv(0, co_env)
    local g0 = getfenv(0)
    local gp = getfenv(print)
    local lx = loadstring("return x")()
    local child = coroutine.create(function()
        return getfenv(0) == co_env
    end)
    local ok_c, child_same = coroutine.resume(child)
    return g0 == co_env, gp == co_env, lx, ok_c and child_same
end)
local ok_co, is_co, is_gp, lx, child_same = coroutine.resume(co_env_test)
assert(ok_co and is_co and is_gp and lx == 777 and child_same)
assert(getfenv(0) == orig_G)

-- Mixed Lua / C / tail / foreachi / coroutine level indexing.
local e1, e2, e3 = { tag = "e1" }, { tag = "e2" }, { tag = "e3" }
local function with_env(env, fn)
    setfenv(fn, env)
    return fn
end

local f3 = with_env(e3, function()
    assert(getfenv(1) == e3)
    assert(getfenv(2) == e2)
    assert(getfenv(3) == e1)
    local ok_p, res = pcall(function()
        local env = getfenv(3)
        return env
    end)
    assert(ok_p and res == e3)
    local ok_pt, r2 = pcall(function()
        return getfenv(2)
    end)
    assert(ok_pt and r2 == e3)
    local ok_pt3, r3_val = pcall(function()
        return getfenv(3)
    end)
    assert(ok_pt3 and r3_val == e2)
    local ok_c, err_c = pcall(function()
        setfenv(2, {})
    end)
    assert(not ok_c and tostring(err_c):find("cannot change environment", 1, true))
    local ok_hi, err_hi = pcall(getfenv, 50)
    assert(not ok_hi and tostring(err_hi):find("invalid level", 1, true))
    local tail = with_env(e3, function()
        local env = getfenv(2)
        return env
    end)
    local function via_tail() return tail() end
    setfenv(via_tail, { tag = "skipped" })
    assert(via_tail() == e3)
    local seen
    table.foreachi({ 1 }, function()
        seen = getfenv(3)
        assert(not pcall(setfenv, 1, {}))
        assert(not pcall(setfenv, 3, {}))
    end)
    assert(seen == e3)
    local co = coroutine.create(with_env(e2, function()
        assert(getfenv(1) == e2)
        local ok_in, val_in = pcall(getfenv, 2)
        assert(ok_in and val_in == e2)
        assert(not pcall(getfenv, 3))
        return "co_ok"
    end))
    local ok_c2, val_c2 = coroutine.resume(co)
    assert(ok_c2 and val_c2 == "co_ok")
    return "ok"
end)
local f2 = with_env(e2, function()
    local r = f3()
    return r
end)
local f1 = with_env(e1, function()
    local r = f2()
    return r
end)
assert(f1() == "ok")
print("conformance_fenv_levels_mixed", lx)
