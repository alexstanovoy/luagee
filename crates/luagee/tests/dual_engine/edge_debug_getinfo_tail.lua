-- expect: ok
-- contract: in_contract
-- Tail-called debug.getinfo(1) must still name the function itself (not its caller) in closed and open modes,
-- while direct non-chained tail getfenv(1)/setfenv(1) continues to target the immediate caller.

local function f() return debug.getinfo(1) end
local function g()
    local info = f()
    return info.currentline, info.func == f, info.func == g
end
local line, is_f, is_g = g()
assert(is_f == true and is_g == false, "tail debug.getinfo(1) must identify f, not g")

local function f2() return debug.getinfo(1, "f").func end
assert(f2() == f2)

local function f3() return (debug.getinfo(1, "f")) end
assert(f3().func == f3)

-- Non-chained tail getfenv(1)/setfenv(1) called from a non-tail call site remains closed-capable.
local function env(tag) return setmetatable({ tag = tag }, { __index = _G }) end
local E_asks = env("asks")
local E_caller = env("caller")
local E_new = env("new")

local function tail_get() return getfenv(1) end
setfenv(tail_get, E_asks)

local function direct_caller()
    local e = tail_get()
    return e
end
setfenv(direct_caller, E_caller)
assert(direct_caller() == E_caller)

local function tail_set(e) return setfenv(1, e) end
local function direct_setter()
    local fn = tail_set(E_new)
    return tag, fn
end
setfenv(direct_setter, E_caller)
local seen_tag, seen_fn = direct_setter()
assert(seen_tag == "new" and seen_fn == direct_setter)

print("edge_debug_getinfo_tail_ok", line, is_f, is_g, seen_tag)
