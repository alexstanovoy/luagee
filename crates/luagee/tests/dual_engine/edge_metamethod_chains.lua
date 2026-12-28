-- expect: ok
-- contract: in_contract
-- Deep metamethod semantics: __index/__newindex chains & cycle limits, __call chains, __tostring,
-- __eq/__lt/__le asymmetry & mixed types, __len Lua 5.1 raw-table behavior, __concat chains,
-- __pairs non-dispatch in Lua 5.1, and error unwinding through pcall/xpcall.

-- 1. Multi-hop __index chain mixing tables and function leaf.
local leaf_hits = 0
local base = setmetatable({ known = 100 }, {
    __index = function(_, k)
        leaf_hits = leaf_hits + 1
        return "leaf:" .. tostring(k)
    end,
})
local cur = base
for i = 1, 12 do
    local t = { ["hop" .. i] = i * 10 }
    setmetatable(t, { __index = cur })
    cur = t
end
assert(cur.hop12 == 120 and cur.hop1 == 10 and cur.known == 100 and cur.missing == "leaf:missing" and leaf_hits == 1)

-- __index cycle detection (100 hops).
local cyc_a, cyc_b = {}, {}
setmetatable(cyc_a, { __index = cyc_b })
setmetatable(cyc_b, { __index = cyc_a })
local ok_ic, err_ic = pcall(function() return cyc_a.x end)
assert(not ok_ic and tostring(err_ic):find("loop in gettable", 1, true) ~= nil)

-- 2. Multi-hop __newindex chain mixing tables and function leaf + cycle detection.
local writes = {}
local sink_t = setmetatable({}, {
    __newindex = function(_, k, v)
        writes[#writes + 1] = tostring(k) .. "=" .. tostring(v)
    end,
})
local ncur = sink_t
for _ = 1, 8 do
    ncur = setmetatable({}, { __newindex = ncur })
end
ncur.alpha = 1
ncur.beta = 2
assert(table.concat(writes, ",") == "alpha=1,beta=2")

local ncyc_a, ncyc_b = {}, {}
setmetatable(ncyc_a, { __newindex = ncyc_b })
setmetatable(ncyc_b, { __newindex = ncyc_a })
local ok_nc, err_nc = pcall(function() ncyc_a.x = 1 end)
assert(not ok_nc and tostring(err_nc):find("loop in settable", 1, true) ~= nil)

-- 3. Deep __call chain with varargs and non-callable error.
local call_fn = function(...)
    local n = select("#", ...)
    local s = 0
    for i = 1, n do
        local v = select(i, ...)
        if type(v) == "number" then s = s + v end
    end
    return n, s
end
local callable = call_fn
for _ = 1, 10 do
    callable = setmetatable({}, { __call = callable })
end
local cn, cs = callable(3, 4, 5)
assert(cn == 13 and cs == 12) -- 10 self tables + 3 numbers

local ok_badcall = pcall(function()
    local bad = setmetatable({}, { __call = 123 })
    return bad()
end)
assert(not ok_badcall)

-- 4. __tostring returning string and error propagation.
local ts_obj = setmetatable({ v = 77 }, {
    __tostring = function(self) return "Box<" .. self.v .. ">" end,
})
assert(tostring(ts_obj) == "Box<77>")
local ts_err = setmetatable({}, {
    __tostring = function() error("ts_boom", 0) end,
})
local ok_ts, msg_ts = pcall(tostring, ts_err)
assert(not ok_ts and msg_ts == "ts_boom")

-- 5. __eq requires identical metamethod function in Lua 5.1; rawequal bypasses __eq.
local eq_calls = 0
local function shared_eq(a, b)
    eq_calls = eq_calls + 1
    return a.v == b.v
end
local mt_eq1 = { __eq = shared_eq }
local mt_eq2 = { __eq = shared_eq }
local mt_eq_diff = { __eq = function(a, b) return a.v == b.v end }
local e1 = setmetatable({ v = 5 }, mt_eq1)
local e2 = setmetatable({ v = 5 }, mt_eq2)
local e3 = setmetatable({ v = 5 }, mt_eq_diff)
assert(e1 == e2 and eq_calls == 1)
assert(not (e1 == e3) and eq_calls == 1) -- distinct __eq closures -> not invoked -> false
assert(not rawequal(e1, e2))

-- 6. __lt and __le fallback (`a <= b` uses `not (b < a)` when __le absent) + mixed-type error.
local lt_only = { __lt = function(a, b) return a.v < b.v end }
local x1 = setmetatable({ v = 10 }, lt_only)
local x2 = setmetatable({ v = 20 }, lt_only)
local x3 = setmetatable({ v = 10 }, lt_only)
assert(x1 < x2 and not (x2 < x1) and x1 <= x2 and x1 <= x3 and not (x2 <= x1))

local le_custom = {
    __lt = function(a, b) return a.v < b.v end,
    __le = function(a, b) return a.v <= b.v + 1 end,
}
local y1 = setmetatable({ v = 11 }, le_custom)
local y2 = setmetatable({ v = 10 }, le_custom)
assert(y1 <= y2 and not (y1 < y2)) -- __le takes precedence over __lt

local ok_cmp = pcall(function() return x1 < y1 end)
assert(not ok_cmp)

-- 7. Lua 5.1 raw #table ignores __len, and pairs() ignores __pairs.
local len_called, pairs_called = false, false
local raw_t = setmetatable({ 10, 20, 30, a = 1 }, {
    __len = function() len_called = true; return 999 end,
    __pairs = function() pairs_called = true; return next, {} end,
})
assert(#raw_t == 3 and not len_called)
local p_count = 0
for _ in pairs(raw_t) do p_count = p_count + 1 end
assert(p_count == 4 and not pairs_called)

-- 8. Right-associative __concat chains and error propagation.
local cat_mt = {
    __concat = function(a, b)
        local sa = type(a) == "table" and a.s or tostring(a)
        local sb = type(b) == "table" and b.s or tostring(b)
        return setmetatable({ s = "(" .. sa .. "+" .. sb .. ")" }, getmetatable(type(a) == "table" and a or b))
    end,
}
local c1 = setmetatable({ s = "X" }, cat_mt)
local c2 = setmetatable({ s = "Y" }, cat_mt)
local cres = "A" .. c1 .. c2 .. "Z"
assert(cres.s == "(A+(X+(Y+Z)))")

local err_cat = setmetatable({}, { __concat = function() error("cat_boom", 0) end })
local ok_cat, msg_cat = pcall(function() return "a" .. err_cat end)
assert(not ok_cat and msg_cat == "cat_boom")

print("edge_metamethod_chains", cn, cs, eq_calls, cres.s, p_count)
