-- expect: ok
-- contract: in_contract
-- Open-mode program with NO static xpcall/getfenv/setfenv/debug references:
-- compiled functions warmed up from compiled code FIRST so they stay compiled
-- must still expose every compiled Lua frame and failing C builtin frame to
-- a dynamically loaded xpcall handler (across error(), nil index, and table.sort).

local calls_err = 0
local function leaf_err(x)
    calls_err = calls_err + 1
    if x then
        error("leafy")
    end
    return calls_err
end
local function mid_err(x)
    local r = leaf_err(x)
    return r
end
function outer_err(x)
    local r = mid_err(x)
    return r
end

local calls_idx = 0
local function leaf_idx(x)
    calls_idx = calls_idx + 1
    if x then
        local t = NOTHING_HERE
        return t.y
    end
    return calls_idx
end
local function mid_idx(x)
    local r = leaf_idx(x)
    return r
end
function outer_idx(x)
    local r = mid_idx(x)
    return r
end

local calls_sort = 0
local function leaf_sort(x)
    calls_sort = calls_sort + 1
    if x then
        table.sort({ 3, 1, 2 }, function(a, b)
            error("cmp_boom")
        end)
    end
    return calls_sort
end
local function mid_sort(x)
    local r = leaf_sort(x)
    return r
end
function outer_sort(x)
    local r = mid_sort(x)
    return r
end

-- Warm up every compiled call chain from compiled code BEFORE any loaded code runs.
for i = 1, 5 do
    outer_err(i > 9)
    outer_idx(i > 9)
    outer_sort(i > 9)
end
assert((pcall(outer_err, tonumber("1") == 1)) == false)
assert((pcall(outer_idx, tonumber("1") == 1)) == false)
assert((pcall(outer_sort, tonumber("1") == 1)) == false)

local probe = assert(loadstring([[
    local fn, expected_levels, expected_setfenv, expected_kept, expected_lines = ...
    local E = setmetatable({}, { __index = _G })
    local got_levels, got_setfenv = {}, {}
    local tb = ""
    local function h(e)
        for l = 2, 8 do
            local ok, v = pcall(getfenv, l)
            got_levels[#got_levels + 1] = not ok and "-" or v == _G and "G" or v == E and "E" or "?"
        end
        for l = 2, 6 do
            local ok = pcall(setfenv, l + 1, getfenv(1))
            got_setfenv[#got_setfenv + 1] = ok and "S" or "x"
        end
        tb = debug.traceback("", 1)
        return e
    end
    local function run()
        local ok, e = xpcall(fn, h, true)
        return ok, e
    end
    setfenv(run, E)
    local ok, e = run()
    assert(not ok, "expected error")
    assert((getfenv(run) == E) == expected_kept, "unexpected run env retention")
    local lv_str = table.concat(got_levels)
    local sf_str = table.concat(got_setfenv)
    assert(lv_str == expected_levels, "levels mismatch: expected " .. expected_levels .. ", got " .. lv_str)
    assert(sf_str == expected_setfenv, "setfenv mismatch: expected " .. expected_setfenv .. ", got " .. sf_str)
    for i = 1, #expected_lines do
        local needle = "edge_fenv_aot_dynamic_xpcall.lua:" .. expected_lines[i]
        assert(tb:find(needle, 1, true) ~= nil, "missing " .. needle .. " in traceback:\n" .. tb)
    end
    return lv_str .. ":" .. sf_str
]] .. " --" .. tostring(1)))

-- Call each probe twice to ensure warmed functions remain traced across repeated xpcall invocations.
local r1a = probe(outer_err, "GGGGGGE", "xSSSx", true, { 12, 17, 21 })
local r1b = probe(outer_err, "GGGGGGE", "xSSSx", true, { 12, 17, 21 })
assert(r1a == r1b)

local r2a = probe(outer_idx, "GGGGGEG", "SSSxS", false, { 30, 35, 39 })
local r2b = probe(outer_idx, "GGGGGEG", "SSSxS", false, { 30, 35, 39 })
assert(r2a == r2b)

local r3a = probe(outer_sort, "GGGGGGG", "xSxSS", true, { 48, 47, 54, 58 })
local r3b = probe(outer_sort, "GGGGGGG", "xSxSS", true, { 48, 47, 54, 58 })
assert(r3a == r3b)

-- Compiled pcall and frame-blind xpcall in an untraced open program must still cut stale
-- runtime callback trace frames (string.gsub callback and buffer:put __tostring) on error.
local intrude = assert(loadstring([[
    local pcall, setfenv, stolen = pcall, setfenv, { tag = "STOLEN" }
    return function()
        local n = 0
        for l = 4, 12 do
            if pcall(setfenv, l, stolen) then
                n = n + 1
            end
        end
        return n
    end
]] .. " --" .. tostring(1)))()

local bad_gsub_p = false
local function filter_gsub_p()
    if bad_gsub_p then
        local t = NOTHING_HERE
        return t.y
    end
    return tag or "clean"
end
local function render_gsub_p()
    local r = string.gsub("x", "x", filter_gsub_p)
    return r
end
local function guarded_gsub_p()
    local ok, r = pcall(render_gsub_p)
    return ok, r
end
for i = 1, 5 do
    guarded_gsub_p()
end
assert(intrude() == 0, "before gsub pcall")
bad_gsub_p = true
local gp_ok = guarded_gsub_p()
bad_gsub_p = false
assert(not gp_ok)
assert(intrude() == 0, "gsub pcall leaked stale trace frame")
local gp_ok2, gp_r2 = guarded_gsub_p()
assert(gp_ok2 and gp_r2 == "clean")

local bad_gsub_x = false
local function filter_gsub_x()
    if bad_gsub_x then
        local t = NOTHING_HERE
        return t.y
    end
    return tag or "clean"
end
local function render_gsub_x()
    local r = string.gsub("x", "x", filter_gsub_x)
    return r
end
local function guarded_gsub_x()
    local ok, r = xpcall(render_gsub_x, function(m)
        return m
    end)
    return ok, r
end
for i = 1, 5 do
    guarded_gsub_x()
end
assert(intrude() == 0, "before gsub xpcall")
bad_gsub_x = true
local gx_ok = guarded_gsub_x()
bad_gsub_x = false
assert(not gx_ok)
assert(intrude() == 0, "gsub xpcall leaked stale trace frame")
local gx_ok2, gx_r2 = guarded_gsub_x()
assert(gx_ok2 and gx_r2 == "clean")

local buffer_mod = require("string.buffer")

local bad_put_p = false
local function filter_put_p()
    if bad_put_p then
        local t = NOTHING_HERE
        return t.y
    end
    return tag or "clean"
end
local function render_put_p()
    local r = buffer_mod.new():put(setmetatable({}, { __tostring = filter_put_p })):get()
    return r
end
local function guarded_put_p()
    local ok, r = pcall(render_put_p)
    return ok, r
end
for i = 1, 5 do
    guarded_put_p()
end
assert(intrude() == 0, "before put pcall")
bad_put_p = true
local pp_ok = guarded_put_p()
bad_put_p = false
assert(not pp_ok)
assert(intrude() == 0, "buffer:put pcall leaked stale trace frame")
local pp_ok2, pp_r2 = guarded_put_p()
assert(pp_ok2 and pp_r2 == "clean")

local bad_put_x = false
local function filter_put_x()
    if bad_put_x then
        local t = NOTHING_HERE
        return t.y
    end
    return tag or "clean"
end
local function render_put_x()
    local r = buffer_mod.new():put(setmetatable({}, { __tostring = filter_put_x })):get()
    return r
end
local function guarded_put_x()
    local ok, r = xpcall(render_put_x, function(m)
        return m
    end)
    return ok, r
end
for i = 1, 5 do
    guarded_put_x()
end
assert(intrude() == 0, "before put xpcall")
bad_put_x = true
local px_ok = guarded_put_x()
bad_put_x = false
assert(not px_ok)
assert(intrude() == 0, "buffer:put xpcall leaked stale trace frame")
local px_ok2, px_r2 = guarded_put_x()
assert(px_ok2 and px_r2 == "clean")

print("EDGE_FENV_AOT_DYNAMIC_XPCALL_OK", r1a, r2a, r3a, gp_r2, gx_r2, pp_r2, px_r2)
