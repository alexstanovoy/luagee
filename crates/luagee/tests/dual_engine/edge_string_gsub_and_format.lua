-- expect: ok
-- contract: in_contract

-- 1. string.gsub with constant pattern and string.upper / string.lower on long matches (> 16 bytes)
--    and multi-capture patterns (must charge capture slice + string.upper/lower copy fuel identically).
local long_a = string.rep("a", 64)
local long_A = string.rep("A", 64)
local long_d = string.rep("7", 48)

local r1, n1 = string.gsub(long_a, "%a+", string.upper)
assert(r1 == long_A and n1 == 1)

local r2, n2 = string.gsub(long_A, "%a+", string.lower)
assert(r2 == long_a and n2 == 1)

local r3, n3 = string.gsub(long_a .. long_d, "(%a+)(%d+)", string.upper)
assert(r3 == long_A and n3 == 1)

local r4, n4 = string.gsub(long_A .. long_d, "(%a+)(%d+)", string.lower)
assert(r4 == long_a and n4 == 1)

-- Position capture as second capture + long first capture
local r5, n5 = string.gsub(long_a, "(%a+)()", string.upper)
assert(r5 == long_A and n5 == 1)

print("sec1", #r1, n1, #r2, n2, #r3, n3, #r4, n4, #r5, n5)

-- 2. C-stack depth parity when string.gsub invokes string.upper / string.lower at MAX_C_DEPTH.
local function nest_resume(n, work)
    if n == 0 then
        return work()
    end
    local co = coroutine.create(function()
        return nest_resume(n - 1, work)
    end)
    local ok, a, b, c = coroutine.resume(co)
    if not ok then
        error(a, 0)
    end
    return a, b, c
end

local ok198, out198, cnt198 = nest_resume(198, function()
    return pcall(function()
        return string.gsub("a", "a", string.upper)
    end)
end)
assert(ok198 == true and out198 == "A" and cnt198 == 1,
    "depth 198 mismatch: " .. tostring(ok198) .. " " .. tostring(out198) .. " " .. tostring(cnt198))

local ok199_up, err199_up = nest_resume(199, function()
    return pcall(function()
        return string.gsub("a", "a", string.upper)
    end)
end)
assert(ok199_up == false,
    "expected C stack overflow for string.upper at depth 199, got ok=true val=" .. tostring(err199_up))
assert(string.find(tostring(err199_up), "C stack overflow", 1, true), "unexpected upper err: " .. tostring(err199_up))

local ok199_lo, err199_lo = nest_resume(199, function()
    return pcall(function()
        return string.gsub("A", "A", string.lower)
    end)
end)
assert(ok199_lo == false,
    "expected C stack overflow for string.lower at depth 199, got ok=true val=" .. tostring(err199_lo))
assert(string.find(tostring(err199_lo), "C stack overflow", 1, true), "unexpected lower err: " .. tostring(err199_lo))

print("sec2", ok198, out198, cnt198, ok199_up, ok199_lo)

-- 3. string.format %s / %q and print with __tostring returning non-strings (floats, ints, booleans, nil, strings).
local function make_ts(v)
    return setmetatable({}, { __tostring = function() return v end })
end

local o_float = make_ts(1.25)
local o_tiny = make_ts(1e-100)
local o_int = make_ts(42)
local o_nil = make_ts(nil)
local o_bool = make_ts(false)
local o_str = make_ts("hi\n\0there")

assert(string.format("%s|%s|%s|%s|%s", o_float, o_tiny, o_int, o_nil, o_bool) == "1.25|1e-100|42|nil|false")
assert(string.format("%q|%q|%q|%q", o_float, o_tiny, o_nil, o_str) == '"1.25"|"1e-100"|"nil"|"hi\\\n\\0there"')
print("sec3", o_float, o_tiny, o_int)

-- 4. string.format %d with negative zero (-0.0)
local nz = -0.0
local mz = -1 * 0
assert(string.format("%d", nz) == "0")
assert(string.format("%d", mz) == "0")
assert(string.format("x=%d!", nz) == "x=0!")
assert(string.format("x=%d!", mz) == "x=0!")
print("sec4", string.format("%d", nz), string.format("%d", mz), string.format("%s", nz))
