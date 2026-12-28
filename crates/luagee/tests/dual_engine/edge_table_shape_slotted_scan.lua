-- expect: ok
-- contract: in_contract
-- Slotted table shape queries from runtime-loaded code must scan lazily with exact fuel parity.

local t = { x = 1, y = 2 }
local N = 10000
for i = 1, N do
    t["k" .. i] = i
end
T = t

local suffix = "--"
for i = 1, 3 do
    suffix = suffix .. tostring(i)
end

local loader = assert(loadstring([[
    local isempty = require("table.isempty")
    local isarray = require("table.isarray")
    local n = 0
    for i = 1, 2000 do
        if isempty(T) then n = n + 1 end
        if isarray(T) then n = n + 1 end
    end
    return n
]] .. suffix))
assert(loader() == 0)
assert(t.x == 1 and t.y == 2)

-- Clear both slots and a prefix of computed keys: first live entry still stops scan early.
t.x = nil
t.y = nil
for i = 1, 25 do
    t["k" .. i] = nil
end
local check_once = assert(loadstring([[
    local isempty = require("table.isempty")
    local isarray = require("table.isarray")
    return isempty(T), isarray(T)
]] .. suffix))
local e1, a1 = check_once()
assert(e1 == false and a1 == false)

-- Clear all keys on a smaller slotted table and verify empty -> contiguous array -> sparse transitions.
local s = { a = 10, b = 20 }
for i = 1, 100 do
    s["m" .. i] = i
end
s.a = nil
s.b = nil
for i = 1, 100 do
    s["m" .. i] = nil
end
S = s
local check_s = assert(loadstring([[
    local isempty = require("table.isempty")
    local isarray = require("table.isarray")
    return isempty(S), isarray(S)
]] .. suffix))
local e2, a2 = check_s()
assert(e2 == true and a2 == true)

s[1] = 100
s[2] = 200
local e3, a3 = check_s()
assert(e3 == false and a3 == true)

s[4] = 400
local e4, a4 = check_s()
assert(e4 == false and a4 == false)

print("edge_table_shape_slotted_scan_ok", e1, a1, e2, a2, e3, a3, e4, a4)
