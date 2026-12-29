-- expect: ok
-- contract: in_contract
-- Regression: AOT's slotted `__index` chain lookup (`vm.inherited`) must stop
-- cleanly on `meta == 0` / nil targets, must enforce the exact 100-step
-- `loop in gettable` bound (counting hops already unrolled before
-- `vm.inherited`), and must spend exact 0-drift fuel on deep and cyclic
-- `__index` chains without falling through into `index_slow`.

-- 1. Chain of length 6 with `__index` in slot >= 4 (`more`) ending at a bare table (`meta == 0`).
local root = { a = 1, b = 2, c = 3, d = 4, target = 42 }
local cur = root
for i = 1, 6 do
    local node = { a = i, b = i, c = i, d = i }
    local mt = { f1 = 1, f2 = 2, f3 = 3, f4 = 4, __index = cur }
    setmetatable(node, mt)
    cur = node
end
assert(cur.target == 42)
assert(cur.missing == nil)

-- 2. Chain where an intermediate metatable lacks `__index` (smaller layout).
local bare_mt = { k = 1 }
local mid = setmetatable({ a = 1, b = 2, c = 3, d = 4 }, bare_mt)
local top = mid
for i = 1, 5 do
    local node = { a = i, b = i, c = i, d = i }
    setmetatable(node, { f1 = 1, f2 = 2, f3 = 3, f4 = 4, __index = top })
    top = node
end
assert(top.missing == nil)

-- 3. Chain of 99 hops (100 tables) finds the field; 100 hops (101 tables) must error with "loop in gettable".
local tail100 = { found = 99 }
local c100 = tail100
for i = 1, 99 do
    local node = { tag = i }
    setmetatable(node, { __index = c100 })
    c100 = node
end
assert(c100.found == 99)

local c101 = setmetatable({ tag = 100 }, { __index = c100 })
local ok101, err101 = pcall(function()
    return c101.found
end)
assert(not ok101 and tostring(err101):find("loop in gettable", 1, true) ~= nil)

-- 4. Cyclic slotted `__index` tables (both missing key and nil-valued slotted key)
-- must error at 100 hops with exact fuel parity (no double-scan in vm.inherited).
local cyc = { a = 1, b = 2 }
cyc.__index = cyc
setmetatable(cyc, cyc)
local ok_cyc, err_cyc = pcall(function()
    return cyc.nope
end)
assert(not ok_cyc and tostring(err_cyc):find("loop in gettable", 1, true) ~= nil)

local cyc2 = { a = 1, b = 2 }
cyc2.__index = cyc2
setmetatable(cyc2, cyc2)
cyc2.a = nil
local ok_cyc2, err_cyc2 = pcall(function()
    return cyc2.a
end)
assert(not ok_cyc2 and tostring(err_cyc2):find("loop in gettable", 1, true) ~= nil)

print("EDGE_INHERITED_INDEX_CHAIN_OK", cur.target, c100.found, ok101, ok_cyc, ok_cyc2)
