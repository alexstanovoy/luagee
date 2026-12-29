-- expect: ok
-- contract: in_contract
-- Regression: __eq, __lt, and __le compare metamethod handlers using Lua raw
-- value equality (NaN ~= NaN, 0.0 == -0.0, equal strings equal), not raw
-- NaN-boxed u64 bit equality, and __eq skips handler comparison when both
-- operands share the exact same metatable (matching PUC Lua 5.1.5 and LuaJIT).

local nan = 0 / 0
local pzero = 0.0
local nzero = -0.0
assert(nan ~= nan)
assert(pzero == nzero)

local function check_err(fn, needle)
    local ok, err = pcall(fn)
    assert(not ok, "expected error containing: " .. needle)
    assert(
        tostring(err):find(needle, 1, true) ~= nil,
        "expected '" .. needle .. "', got: " .. tostring(err)
    )
end

-- 1. __eq with NaN handler: shared metatable invokes the handler directly (PUC 5.1.5 / LuaJIT),
--    while distinct metatables compare handlers (NaN ~= NaN) and return false without calling NaN.
local mt_nan_shared = { __eq = nan, __lt = nan, __le = nan }
local a1 = setmetatable({}, mt_nan_shared)
local a2 = setmetatable({}, mt_nan_shared)
check_err(function() return a1 == a2 end, "attempt to call a number value")
check_err(function() return a1 ~= a2 end, "attempt to call a number value")

local b1 = setmetatable({}, { __eq = nan, __lt = nan, __le = nan })
local b2 = setmetatable({}, { __eq = nan, __lt = nan, __le = nan })
assert((b1 == b2) == false)
assert((b1 ~= b2) == true)

-- 2. __lt and __le with NaN handler must raise compare error on both shared and distinct metatables.
check_err(function() return a1 < a2 end, "attempt to compare two table values")
check_err(function() return a1 <= a2 end, "attempt to compare two table values")
check_err(function() return b1 < b2 end, "attempt to compare two table values")
check_err(function() return b1 <= b2 end, "attempt to compare two table values")

-- __le fallback to __lt with NaN handler
local c1 = setmetatable({}, { __lt = nan })
local c2 = setmetatable({}, { __lt = nan })
check_err(function() return c1 <= c2 end, "attempt to compare two table values")

-- 3. __eq, __lt, __le with +0.0 vs -0.0 handlers must treat handlers as equal and try to call them.
local z1 = setmetatable({}, { __eq = pzero, __lt = pzero, __le = pzero })
local z2 = setmetatable({}, { __eq = nzero, __lt = nzero, __le = nzero })
check_err(function() return z1 == z2 end, "attempt to call a number value")
check_err(function() return z1 ~= z2 end, "attempt to call a number value")
check_err(function() return z1 < z2 end, "attempt to call a number value")
check_err(function() return z1 <= z2 end, "attempt to call a number value")

-- __le fallback to __lt with +0.0 vs -0.0
local zlt1 = setmetatable({}, { __lt = pzero })
local zlt2 = setmetatable({}, { __lt = nzero })
check_err(function() return zlt1 <= zlt2 end, "attempt to call a number value")

-- 4. Dynamically built equal long strings (> 38 bytes) as comparison handlers (zero fuel drift too).
local ls1 = string.rep("abab", 12)
local ls2 = string.rep("ab", 24)
assert(ls1 == ls2)
local s1 = setmetatable({}, { __eq = ls1, __lt = ls1, __le = ls1 })
local s2 = setmetatable({}, { __eq = ls2, __lt = ls2, __le = ls2 })
check_err(function() return s1 == s2 end, "attempt to call a string value")
check_err(function() return s1 < s2 end, "attempt to call a string value")
check_err(function() return s1 <= s2 end, "attempt to call a string value")

-- 5. Inside a yielding coroutine to exercise async eq_step/lt_step/le_step paths.
local co = coroutine.create(function()
    coroutine.yield(b1 == b2)
    local ok_shared = pcall(function() return a1 == a2 end)
    coroutine.yield(ok_shared)
    local ok_z = pcall(function() return z1 == z2 end)
    coroutine.yield(ok_z)
    local ok_lt = pcall(function() return a1 < a2 end)
    return ok_lt
end)
local ok1, r1 = coroutine.resume(co)
local ok2, r2 = coroutine.resume(co)
local ok3, r3 = coroutine.resume(co)
local ok4, r4 = coroutine.resume(co)
assert(ok1 and r1 == false)
assert(ok2 and r2 == false)
assert(ok3 and r3 == false)
assert(ok4 and r4 == false)

print("EDGE_METAMETHOD_HANDLER_EQUALITY_OK", b1 == b2, r1, r2, r3, r4)
