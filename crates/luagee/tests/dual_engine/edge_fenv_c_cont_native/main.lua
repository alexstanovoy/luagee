-- expect: ok
-- contract: in_contract
-- Regression: getfenv/setfenv stack levels must count both C continuations (pcall/xpcall)
-- and stacked non-resumable native boundaries (load, require, dofile, string.format).

local orig_G = getfenv(0)
local custom = setmetatable({ tag = "outer_custom" }, { __index = _G })

local function run_in_custom()
    setfenv(1, custom)

    -- 1. pcall(load, reader): reader(1) -> load(2, C) -> pcall(3, C) -> run_in_custom(4, Lua)
    local done1 = false
    local l2, l3, l4, s3_ok, s4_ok
    local ok1, fn1 = pcall(load, function()
        if done1 then return nil end
        done1 = true
        l2 = getfenv(2)
        l3 = getfenv(3)
        l4 = getfenv(4)
        -- Inside pcall(setfenv, N, {}): 1=inner pcall, 2=reader, 3=load (C), 4=outer pcall (C)
        s3_ok = pcall(setfenv, 3, { hijacked = true })
        s4_ok = pcall(setfenv, 4, { hijacked = true })
        return "return 1"
    end)
    assert(ok1 and type(fn1) == "function")
    assert(l2 == orig_G, "pcall(load): level 2 must be C load")
    assert(l3 == orig_G, "pcall(load): level 3 must be C pcall")
    assert(l4 == custom, "pcall(load): level 4 must be Lua caller")
    assert(not s3_ok and not s4_ok, "pcall(load): setfenv must reject C load and C pcall")
    assert(getfenv(1) == custom, "pcall(load): caller env must stay intact")

    -- 2. pcall(pcall, load, reader): reader(1) -> load(2, C) -> pcall(3, C) -> pcall(4, C) -> caller(5, Lua)
    local done2 = false
    local p2, p3, p4, p5, ps4_ok, ps5_ok
    local ok2a, ok2b = pcall(pcall, load, function()
        if done2 then return nil end
        done2 = true
        p2 = getfenv(2)
        p3 = getfenv(3)
        p4 = getfenv(4)
        p5 = getfenv(5)
        ps4_ok = pcall(setfenv, 4, { hijacked = true })
        ps5_ok = pcall(setfenv, 5, { hijacked = true })
        return "return 2"
    end)
    assert(ok2a and ok2b)
    assert(p2 == orig_G and p3 == orig_G and p4 == orig_G and p5 == custom and not ps4_ok and not ps5_ok)

    -- 3. pcall(string.format, "%s", obj): __tostring(1) -> format(2, C) -> pcall(3, C) -> caller(4, Lua)
    local f2, f3, f4, fs3_ok, fs4_ok
    local obj = setmetatable({}, {
        __tostring = function()
            f2 = getfenv(2)
            f3 = getfenv(3)
            f4 = getfenv(4)
            fs3_ok = pcall(setfenv, 3, { hijacked = true })
            fs4_ok = pcall(setfenv, 4, { hijacked = true })
            return "fmt_ok"
        end,
    })
    local ok3, res3 = pcall(string.format, "%s", obj)
    assert(ok3 and res3 == "fmt_ok")
    assert(f2 == orig_G and f3 == orig_G and f4 == custom and not fs3_ok and not fs4_ok)

    -- 4. pcall(require, "probe_mod"): mod(1) -> require(2, C) -> pcall(3, C) -> caller(4, Lua)
    local ok4, r4 = pcall(require, "probe_mod")
    assert(ok4, "ok4 failed: " .. tostring(r4))
    assert(r4.l2 == orig_G and r4.l3 == orig_G and r4.l4 == custom)
    assert(not r4.s3_ok and not r4.s4_ok)

    -- 5. pcall(dofile, "probe_mod"): mod(1) -> dofile(2, C) -> pcall(3, C) -> caller(4, Lua)
    local ok5, r5 = pcall(dofile, "probe_mod")
    assert(ok5 and r5.l2 == orig_G and r5.l3 == orig_G and r5.l4 == custom)
    assert(not r5.s3_ok and not r5.s4_ok)

    -- 6a. xpcall handler on VM error (nil + 1): handler(1) -> boom(2, Lua) -> xpcall(3, C) -> caller(4, Lua)
    local boom_env = setmetatable({ tag = "boom_env" }, { __index = orig_G })
    local function boom_vm()
        local x = nil
        return x + 1
    end
    setfenv(boom_vm, boom_env)
    local x2, x3, x4
    local ok6a = xpcall(boom_vm, function()
        x2, x3, x4 = getfenv(2), getfenv(3), getfenv(4)
        return "handled_vm"
    end)
    assert(not ok6a and x2 == boom_env and x3 == orig_G and x4 == custom)

    -- 6b. xpcall handler on error("boom"): handler(1) -> error(2, C) -> boom(3, Lua) -> xpcall(4, C) -> caller(5, Lua)
    local function boom_err()
        error("boom")
    end
    setfenv(boom_err, boom_env)
    local e2, e3, e4, e5
    local ok6b = xpcall(boom_err, function()
        e2, e3, e4, e5 = getfenv(2), getfenv(3), getfenv(4), getfenv(5)
        return "handled_err"
    end)
    assert(not ok6b and e2 == orig_G and e3 == boom_env and e4 == orig_G and e5 == custom)

    -- 7. Tail-called getfenv inside reader under pcall(load, reader)
    local done7 = false
    local t1, t2, t3, t4
    local function tail_get(lvl)
        return getfenv(lvl)
    end
    local ok7, fn7 = pcall(load, function()
        if done7 then return nil end
        done7 = true
        t1 = tail_get(1)
        t2 = tail_get(2)
        t3 = tail_get(3)
        t4 = tail_get(4)
        return "return 7"
    end)
    assert(ok7 and type(fn7) == "function")
    assert(t1 == custom and t2 == orig_G and t3 == orig_G and t4 == custom)

    assert(getfenv(1) == custom)
    return "EDGE_FENV_C_CONT_NATIVE_OK"
end

-- 8. C functions at the base of a coroutine (no Lua frame below them).
local fmt_ok3, fmt_e3, fmt_ok4, fmt_set3
coroutine.wrap(string.format)("%s", setmetatable({}, {
    __tostring = function()
        fmt_ok3, fmt_e3 = pcall(getfenv, 3)
        fmt_ok4 = pcall(getfenv, 4)
        fmt_set3 = pcall(setfenv, 3, { hijacked = true })
        return "x"
    end,
}))
assert(fmt_ok3 and fmt_e3 == orig_G, "coroutine.wrap(string.format): level 3 must be C format")
assert(not fmt_ok4, "coroutine.wrap(string.format): level 4 must be invalid")
assert(not fmt_set3, "coroutine.wrap(string.format): setfenv on C format must fail")

local done8a = false
local ld_ok3, ld_e3, ld_ok4, ld_set3
coroutine.wrap(load)(function()
    if done8a then return nil end
    done8a = true
    ld_ok3, ld_e3 = pcall(getfenv, 3)
    ld_ok4 = pcall(getfenv, 4)
    ld_set3 = pcall(setfenv, 3, { hijacked = true })
    return "return 1"
end)
assert(ld_ok3 and ld_e3 == orig_G, "coroutine.wrap(load): level 3 must be C load")
assert(not ld_ok4, "coroutine.wrap(load): level 4 must be invalid")
assert(not ld_set3, "coroutine.wrap(load): setfenv on C load must fail")

local done8b = false
local pl_ok3, pl_e3, pl_ok4, pl_e4, pl_ok5, pl_set3, pl_set4
coroutine.wrap(pcall)(load, function()
    if done8b then return nil end
    done8b = true
    pl_ok3, pl_e3 = pcall(getfenv, 3)
    pl_ok4, pl_e4 = pcall(getfenv, 4)
    pl_ok5 = pcall(getfenv, 5)
    pl_set3 = pcall(setfenv, 3, { hijacked = true })
    pl_set4 = pcall(setfenv, 4, { hijacked = true })
    return "return 1"
end)
assert(pl_ok3 and pl_e3 == orig_G, "coroutine.wrap(pcall)(load): level 3 must be C load")
assert(pl_ok4 and pl_e4 == orig_G, "coroutine.wrap(pcall)(load): level 4 must be C pcall")
assert(not pl_ok5, "coroutine.wrap(pcall)(load): level 5 must be invalid")
assert(not pl_set3 and not pl_set4, "coroutine.wrap(pcall)(load): setfenv on C load/pcall must fail")

print(run_in_custom())
