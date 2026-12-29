-- expect: ok
-- contract: in_contract
-- Compiled AOT open-mode C-frame tracing parity with interpreter and LuaJIT:
-- xpcall, pcall, error, assert, string.gsub, table.sort, string.format,
-- table.foreach/foreachi, table.move, tostring, non-callable errors, coroutines,
-- and loadstring-invoked xpcall handlers.

local function make_env(tag)
    return setmetatable({ tag = tag }, { __index = _G })
end

local function env_tag(level)
    local ok, e = pcall(getfenv, level + 2)
    if not ok then
        return "INVALID"
    end
    if e == _G then
        return "G"
    end
    return e.tag or "OTHER"
end

local function setfenv_refused(level)
    local ok, err = pcall(setfenv, level + 2, { hijacked = true })
    return (not ok) and tostring(err):find("cannot change environment", 1, true) ~= nil
end

local function snapshot(max_level)
    local out = {}
    for lvl = 1, max_level do
        out[#out + 1] = env_tag(lvl + 1)
    end
    return table.concat(out, ",")
end

local run_env = make_env("run")
local boom_env = make_env("boom")
local cb_env = make_env("cb")
local h_env = make_env("h")

-- 1. xpcall(boom, h) with VM error (1 + nil): h(1), boom(2), C xpcall(3), run(4).
local seen1, refused1
local h1 = setfenv(function(err)
    seen1 = snapshot(4)
    refused1 = setfenv_refused(3)
    return err
end, h_env)
local boom_vm = setfenv(function()
    local a = 1
    local b = nil
    return a + b
end, boom_env)
local run1 = setfenv(function()
    local ok, e = xpcall(boom_vm, h1)
    return ok, e
end, run_env)
local ok1 = run1()
assert(not ok1)
assert(seen1 == "h,boom,G,run", "case 1: got " .. tostring(seen1))
assert(refused1, "case 1: setfenv(3) on xpcall must be refused")
assert(getfenv(run1) == run_env, "case 1: run1 env hijacked")

-- 2. xpcall(boom_err, h) with inlined error("boom"): h(1), C error(2), boom(3), C xpcall(4), run(5).
local seen2, ref2_err, ref2_xp, tb2
local h2 = setfenv(function(err)
    seen2 = snapshot(5)
    ref2_err = setfenv_refused(2)
    ref2_xp = setfenv_refused(4)
    tb2 = debug.traceback("", 1)
    return err
end, h_env)
local boom_err = setfenv(function()
    error("boom_err")
end, boom_env)
local run2 = setfenv(function()
    local ok, e = xpcall(boom_err, h2)
    return ok, e
end, run_env)
local ok2 = run2()
assert(not ok2)
assert(seen2 == "h,G,boom,G,run", "case 2: got " .. tostring(seen2))
assert(ref2_err and ref2_xp, "case 2: setfenv on error/xpcall must be refused")
assert(getfenv(run2) == run_env and getfenv(boom_err) == boom_env)
assert(tb2:find("edge_fenv_aot_c_frames.lua", 1, true) ~= nil)

-- 3. xpcall(boom_assert, h) with inlined assert(false): h(1), C assert(2), boom(3), C xpcall(4), run(5).
local seen3, ref3
local h3 = setfenv(function(err)
    seen3 = snapshot(5)
    ref3 = setfenv_refused(2) and setfenv_refused(4)
    return err
end, h_env)
local boom_assert = setfenv(function()
    assert(false, "nope")
end, boom_env)
local run3 = setfenv(function()
    local ok, e = xpcall(boom_assert, h3)
    return ok, e
end, run_env)
assert(not run3())
assert(seen3 == "h,G,boom,G,run", "case 3: got " .. tostring(seen3))
assert(ref3)

-- 4. Compiled callbacks inside string.gsub, table.sort, string.format, table.foreach/foreachi, table.move.
local seen_gsub, ref_gsub
local cb_gsub = setfenv(function()
    seen_gsub = snapshot(3)
    ref_gsub = setfenv_refused(2)
    return "X"
end, cb_env)
local run_gsub = setfenv(function()
    local s = string.gsub("a", "a", cb_gsub)
    return s
end, run_env)
assert(run_gsub() == "X")
assert(seen_gsub == "cb,G,run", "gsub cb: got " .. tostring(seen_gsub))
assert(ref_gsub and getfenv(run_gsub) == run_env)

local seen_sort, ref_sort
local cmp_sort = setfenv(function(a, b)
    if not seen_sort then
        seen_sort = snapshot(3)
        ref_sort = setfenv_refused(2)
    end
    return a < b
end, cb_env)
local run_sort = setfenv(function()
    local t = { 2, 1 }
    table.sort(t, cmp_sort)
    return t[1]
end, run_env)
assert(run_sort() == 1)
assert(seen_sort == "cb,G,run", "sort cb: got " .. tostring(seen_sort))
assert(ref_sort and getfenv(run_sort) == run_env)

local seen_fmt, ref_fmt
local fmt_obj = setmetatable({}, {
    __tostring = setfenv(function()
        seen_fmt = snapshot(3)
        ref_fmt = setfenv_refused(2)
        return "FMT"
    end, cb_env),
})
local run_fmt = setfenv(function()
    local s = string.format("%s", fmt_obj)
    return s
end, run_env)
assert(run_fmt() == "FMT")
assert(seen_fmt == "cb,G,run", "format cb: got " .. tostring(seen_fmt))
assert(ref_fmt and getfenv(run_fmt) == run_env)

local seen_fe, ref_fe
local cb_fe = setfenv(function()
    seen_fe = snapshot(3)
    ref_fe = setfenv_refused(2)
end, cb_env)
local run_fe = setfenv(function()
    table.foreach({ k = 1 }, cb_fe)
end, run_env)
run_fe()
assert(seen_fe == "cb,G,run", "foreach cb: got " .. tostring(seen_fe))
assert(ref_fe and getfenv(run_fe) == run_env)

local seen_mv, ref_mv
local mv_mt = {
    __eq = setfenv(function()
        seen_mv = snapshot(3)
        ref_mv = setfenv_refused(2)
        return false
    end, cb_env),
}
local mv_a, mv_b = setmetatable({ 10, 20 }, mv_mt), setmetatable({ 0, 0 }, mv_mt)
local run_mv = setfenv(function()
    local r = table.move(mv_a, 1, 2, 2, mv_b)
    return r
end, run_env)
run_mv()
assert(seen_mv == "cb,G,run", "move __eq cb: got " .. tostring(seen_mv))
assert(ref_mv and getfenv(run_mv) == run_env)

-- 5. Callback error inside gsub / sort / format caught by xpcall.
local seen_gsub_err, ref_gsub_err
local h_cb = setfenv(function(err)
    seen_gsub_err = snapshot(6)
    ref_gsub_err = setfenv_refused(3) and setfenv_refused(5)
    return err
end, h_env)
local bad_cb = setfenv(function()
    local z = nil
    return z + 1
end, cb_env)
local wrap_gsub = setfenv(function()
    local s = string.gsub("a", "a", bad_cb)
    return s
end, boom_env)
local run_gsub_err = setfenv(function()
    local ok, e = xpcall(wrap_gsub, h_cb)
    return ok, e
end, run_env)
assert(not run_gsub_err())
assert(seen_gsub_err == "h,cb,G,boom,G,run", "gsub err: got " .. tostring(seen_gsub_err))
assert(ref_gsub_err)

-- 6. Failing builtins (arg error, mid-run error, inlined non-resumable, bad __tostring, non-callable).
local function check_xp(label, fn, expected_snap, c_levels)
    local got, ok_ref = nil, true
    local handler = setfenv(function(err)
        got = snapshot(#c_levels > 0 and 5 or 4)
        for i = 1, #c_levels do
            if not setfenv_refused(c_levels[i]) then
                ok_ref = false
            end
        end
        return err
    end, h_env)
    local runner = setfenv(function()
        local ok, e = xpcall(fn, handler)
        return ok, e
    end, run_env)
    local ok = runner()
    assert(not ok, label .. ": expected failure")
    assert(got:sub(1, #expected_snap) == expected_snap, label .. ": expected " .. expected_snap .. ", got " .. tostring(got))
    assert(ok_ref, label .. ": C-frame setfenv not refused")
    assert(getfenv(runner) == run_env, label .. ": runner env hijacked")
end

check_xp("gsub_arg", string.gsub, "h,G,G,run", { 2, 3 })
check_xp("gsub_mid", setfenv(function() local s = string.gsub("a", "%", "") return s end, boom_env), "h,G,boom,G,run", { 2, 4 })
check_xp("char_err", setfenv(function() local s = string.char(999) return s end, boom_env), "h,G,boom,G,run", { 2, 4 })
check_xp("bad_tostr", setfenv(function() local s = tostring(setmetatable({}, { __tostring = 123 })) return s end, boom_env), "h,G,boom,G,run", { 2, 4 })
check_xp("not_callable_in_lua", setfenv(function() local x = 123; local r = x(); return r end, boom_env), "h,boom,G,run", { 3 })
check_xp("not_callable_xpcall", 123, "h,G,run", { 2 })

-- 7. Coroutine with xpcall + gsub + error.
local co_seen, co_ref
local h_co = setfenv(function(err)
    co_seen = snapshot(7)
    co_ref = setfenv_refused(2) and setfenv_refused(4) and setfenv_refused(6)
    return err
end, h_env)
local co_cb = setfenv(function()
    error("co_boom")
end, cb_env)
local co_mid = setfenv(function()
    local s = string.gsub("a", "a", co_cb)
    return s
end, boom_env)
local co_run = setfenv(function()
    local ok, e = xpcall(co_mid, h_co)
    return ok, e
end, run_env)
local ok_co = coroutine.wrap(co_run)()
assert(not ok_co)
assert(co_seen == "h,G,cb,G,boom,G,run", "co: got " .. tostring(co_seen))
assert(co_ref and getfenv(co_run) == run_env)

-- 8. Dynamically loaded code invoking xpcall over compiled functions.
local dyn_leaf = setfenv(function()
    error("dyn_boom")
end, cb_env)
local dyn_mid = setfenv(function()
    local r = dyn_leaf()
    return r
end, boom_env)
local dyn_probe = assert(loadstring([[
    local mid, snap, refused = ...
    local got, ok_ref
    local ok, err = xpcall(mid, function(e)
        got = snap(5)
        ok_ref = refused(2) and refused(5)
        return e
    end)
    return ok, got, ok_ref
]] .. " --" .. tostring(1)))
local dok, dgot, dref = dyn_probe(dyn_mid, snapshot, setfenv_refused)
assert(not dok and dref, "dyn xpcall failed")
assert(dgot == "G,G,cb,boom,G", "dyn xpcall: got " .. tostring(dgot))

-- 9. Failing reader inside load(reader) must not leave stale frames on the call trace.
local load_boom = setfenv(function()
    error("reader_boom")
end, boom_env)
local load_bad_piece = setfenv(function()
    return {}
end, boom_env)
local load_single = setfenv(function()
    local f, err = load(load_boom)
    assert(f == nil and err ~= nil)
    local s = snapshot(3)
    return s
end, run_env)
assert(load_single() == "run,G,INVALID", "load(boom) leaked trace frames: " .. tostring(load_single()))

local load_triple = setfenv(function()
    load(load_boom)
    load(load_boom)
    load(load_boom)
    local s = snapshot(3)
    return s
end, run_env)
assert(load_triple() == "run,G,INVALID", "3x load(boom) leaked trace frames")

local load_piece = setfenv(function()
    local f, err = load(load_bad_piece)
    assert(f == nil and err ~= nil)
    local s = snapshot(3)
    return s
end, run_env)
assert(load_piece() == "run,G,INVALID", "load(bad_piece) leaked trace frames")

local load_hijack_inner = setfenv(function()
    load(load_boom)
    local ok_set = pcall(setfenv, 4, { hit = true })
    return ok_set
end, boom_env)
local load_hijack_outer = setfenv(function()
    local ok_set = load_hijack_inner()
    return ok_set, hit
end, run_env)
local h_ok, h_set, h_hit = pcall(load_hijack_outer)
assert(h_ok and not h_set and h_hit == nil and getfenv(load_hijack_outer) == run_env, "load(boom) allowed setfenv hijack")

for i = 1, 5 do
    load(load_boom)
end
assert(snapshot(2) == "G,INVALID", "loop load(boom) leaked trace frames")

-- 10. Tail-position non-resumable builtins (return error(...), return assert(...), return require(...))
--     keep the caller's Lua frame and push their own C frame identically in compiled and dynamic code.
local tail_err_comp = setfenv(function()
    return error("tail_err_comp")
end, boom_env)
local tail_assert_comp = setfenv(function()
    return assert(false, "tail_assert_comp")
end, boom_env)
check_xp("tail_err_comp", tail_err_comp, "h,G,boom,G,run", { 2, 4 })
check_xp("tail_assert_comp", tail_assert_comp, "h,G,boom,G,run", { 2, 4 })

local tail_req_seen, tail_req_ref
package.preload["tail_req_comp_mod"] = setfenv(function()
    tail_req_seen = snapshot(4)
    tail_req_ref = setfenv_refused(2)
    return { ok = true }
end, cb_env)
local tail_req_inner = setfenv(function()
    return require("tail_req_comp_mod")
end, boom_env)
local tail_req_outer = setfenv(function()
    local m = tail_req_inner()
    return m
end, run_env)
assert(tail_req_outer().ok == true)
assert(tail_req_seen == "cb,G,boom,run", "tail require compiled: got " .. tostring(tail_req_seen))
assert(tail_req_ref and getfenv(tail_req_inner) == boom_env and getfenv(tail_req_outer) == run_env)

local dyn_tail = assert(loadstring([[
    local boom_env, cb_env, run_env, snapshot, setfenv_refused, check_xp = ...
    local tail_err_dyn = setfenv(function()
        return error("tail_err_dyn")
    end, boom_env)
    check_xp("tail_err_dyn", tail_err_dyn, "h,G,boom,G,run", { 2, 4 })

    local seen_dyn, ref_dyn
    package.preload["tail_req_dyn_mod"] = setfenv(function()
        seen_dyn = snapshot(4)
        ref_dyn = setfenv_refused(2)
        return { ok = 2 }
    end, cb_env)
    local req_inner = setfenv(function()
        return require("tail_req_dyn_mod")
    end, boom_env)
    local req_outer = setfenv(function()
        local m = req_inner()
        return m
    end, run_env)
    assert(req_outer().ok == 2)
    assert(seen_dyn == "cb,G,boom,run", "tail require dyn: got " .. tostring(seen_dyn))
    assert(ref_dyn and getfenv(req_inner) == boom_env and getfenv(req_outer) == run_env)
    return seen_dyn
]] .. " --" .. tostring(1)))
local dyn_tail_seen = dyn_tail(boom_env, cb_env, run_env, snapshot, setfenv_refused, check_xp)

print("EDGE_FENV_AOT_C_FRAMES_OK", seen1, seen2, seen_gsub, seen_gsub_err, co_seen, dgot, tail_req_seen, dyn_tail_seen)
