-- expect: ok
-- contract: in_contract
-- Tail-chained getfenv(1)/setfenv(1)/getfenv(2) must follow surviving frames past replaced tail callers.

local function env(name)
    return setmetatable({ name = name }, { __index = _G })
end

-- 1. Chained tail getfenv(1): mid is replaced by tail call, so asks sees outer's environment.
local E1, E2, E3 = env("one"), env("two"), env("three")
local function asks1() return getfenv(1) end
local function mid1() return asks1() end
local function outer1() local e = mid1() return e end
setfenv(asks1, E1)
setfenv(mid1, E2)
setfenv(outer1, E3)
local r1 = outer1()
assert(r1 == E3 and r1 ~= E1 and r1 ~= E2 and r1 ~= _G)

-- 2. Chained tail setfenv(1): mutates outer's globals, leaving mid and _G untouched.
local E_new = env("updated")
chain_global = "global"
local function sets1(e) return setfenv(1, e) end
local function mid_set(e) return sets1(e) end
local function outer_set()
    local f = mid_set(E_new)
    return name, chain_global, f
end
local got_name, got_global, got_fn = outer_set()
assert(got_name == "updated")
assert(got_global == "global")
assert(got_fn == outer_set and got_fn ~= mid_set and got_fn ~= sets1)
assert(getfenv(mid_set) == _G)
assert(getfenv(outer_set) == E_new)

-- 3. Non-tail getfenv(2) reached through a tail caller sees outer's environment.
local function asks2() local e = getfenv(2) return e end
local function mid2() return asks2() end
local function outer2() local e = mid2() return e end
setfenv(asks2, E1)
setfenv(mid2, E2)
setfenv(outer2, E3)
local r2 = outer2()
assert(r2 == E3 and r2 ~= E1 and r2 ~= E2)

-- 4. Method tail call reaching getfenv(1) also sees surviving caller.
local obj = {
    asks = function(self) return getfenv(1) end,
}
setfenv(obj.asks, E1)
local function mid_method(o) return o:asks() end
local function outer_method() local e = mid_method(obj) return e end
setfenv(mid_method, E2)
setfenv(outer_method, E3)
local r3 = outer_method()
assert(r3 == E3)

print("edge_tail_fenv_chain_ok", r1.name, got_name, r2.name, r3.name)
