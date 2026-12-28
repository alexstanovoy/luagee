-- expect: ok
-- contract: in_contract
-- Resumable coroutine.yield across all VM metamethods and error/traceback unwinding.

local function drive(fn)
    local co = coroutine.create(fn)
    local yields = {}
    local arg = nil
    while true do
        local ok, a, b = coroutine.resume(co, arg)
        assert(ok, tostring(a))
        if coroutine.status(co) == "dead" then
            return a, yields
        end
        yields[#yields + 1] = a
        arg = b
    end
end

local mt = {
    __add = function(a, b) return coroutine.yield("add", a.v + b.v) end,
    __sub = function(a, b) return coroutine.yield("sub", a.v - b.v) end,
    __mul = function(a, b) return coroutine.yield("mul", a.v * b.v) end,
    __div = function(a, b) return coroutine.yield("div", a.v / b.v) end,
    __mod = function(a, b) return coroutine.yield("mod", a.v % b.v) end,
    __pow = function(a, b) return coroutine.yield("pow", a.v ^ b.v) end,
    __unm = function(a) return coroutine.yield("unm", -a.v) end,
    __concat = function(a, b)
        local av = type(a) == "table" and a.v or a
        local bv = type(b) == "table" and b.v or b
        return coroutine.yield("concat", tostring(av) .. ":" .. tostring(bv))
    end,
    __eq = function(a, b) return coroutine.yield("eq", a.v == b.v) end,
    __lt = function(a, b) return coroutine.yield("lt", a.v < b.v) end,
    __le = function(a, b) return coroutine.yield("le", a.v <= b.v) end,
    __index = function(self, k) return coroutine.yield("index:" .. k, self.v * 10) end,
    __newindex = function(self, k, v)
        local r = coroutine.yield("newindex:" .. k, v)
        rawset(self, k, r)
    end,
    __call = function(self, x) return coroutine.yield("call", self.v + x) end,
}

local function box(v) return setmetatable({ v = v }, mt) end

local res, yields = drive(function()
    local a, b = box(6), box(2)
    local r_add = a + b
    local r_sub = a - b
    local r_mul = a * b
    local r_div = a / b
    local r_mod = box(7) % box(4)
    local r_pow = box(2) ^ box(5)
    local r_unm = -a
    local r_cat = "L" .. a .. "M" .. b .. "R"
    local r_eq = (a == box(6))
    local r_lt = (b < a)
    local r_le = (a <= box(6))
    local r_idx = a.missing
    a.added = 99
    local r_call = a(14)
    return table.concat({
        r_add, r_sub, r_mul, r_div, r_mod, r_pow, r_unm, r_cat,
        tostring(r_eq), tostring(r_lt), tostring(r_le), r_idx, a.added, r_call,
    }, "|")
end)

assert(res == "8|4|12|3|3|32|-6|L6:M2:R|true|true|true|60|99|20", res)
assert(#yields == 15, tostring(#yields))

-- Yielding inside a metamethod that then raises an error unwinds cleanly through pcall.
local err_mt = {
    __add = function()
        coroutine.yield("before_err")
        error("mm_boom", 0)
    end,
}
local co_err = coroutine.create(function()
    return pcall(function() return setmetatable({}, err_mt) + 1 end)
end)
local ok1, y1 = coroutine.resume(co_err)
assert(ok1 and y1 == "before_err")
local ok2, pok, perr = coroutine.resume(co_err)
assert(ok2 and pok == false and perr == "mm_boom")

print("yield_continuations_metamethods", res, #yields)
