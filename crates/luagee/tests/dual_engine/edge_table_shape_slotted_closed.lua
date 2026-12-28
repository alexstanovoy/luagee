-- expect: ok
-- contract: in_contract
-- Slotted table isempty/isarray/nkeys/clone transitions in closed and open modes with exact fuel parity.

local isempty = require("table.isempty")
local isarray = require("table.isarray")
local nkeys = require("table.nkeys")
local clone = require("table.clone")

local t = { x = 1, y = 2 }
for i = 1, 5000 do
    t["k" .. i] = i
end

local hits = 0
for i = 1, 500 do
    if isempty(t) then hits = hits + 1 end
    if isarray(t) then hits = hits + 1 end
end
assert(hits == 0)
assert(nkeys(t) == 5002)

t.x = nil
t.y = nil
for i = 1, 30 do
    t["k" .. i] = nil
end
assert(isempty(t) == false)
assert(isarray(t) == false)
assert(nkeys(t) == 4970)

local s = { alpha = 1, beta = 2 }
for i = 1, 64 do
    s["f" .. i] = i
end
s.alpha = nil
s.beta = nil
for i = 1, 64 do
    s["f" .. i] = nil
end
assert(isempty(s) == true)
assert(isarray(s) == true)
assert(nkeys(s) == 0)

s[1] = "one"
s[2] = "two"
assert(isempty(s) == false)
assert(isarray(s) == true)
local c = clone(s)
assert(c[1] == "one" and c[2] == "two" and isarray(c) == true)

s[4] = "four"
assert(isarray(s) == false)

s.alpha = 99
assert(isarray(s) == false and nkeys(s) == 4)

print("edge_table_shape_slotted_closed_ok", hits, nkeys(t), nkeys(s))
