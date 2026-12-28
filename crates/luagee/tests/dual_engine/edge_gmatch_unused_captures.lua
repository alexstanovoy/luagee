-- expect: ok
-- contract: in_contract
-- Compiled gmatch/find/match with unused or discarded long captures must maintain exact fuel parity.

local inputs = { "", "a", "a b c", ("word "):rep(9), ("a"):rep(80) }

-- 1. Unused loop variable on whole-match gmatch.
local n1 = 0
for _, s in ipairs(inputs) do
    for a in s:gmatch("%w+") do
        n1 = n1 + 1
    end
end
assert(n1 == 14)

-- 2. Unused loop variable on long constant pattern.
local n2 = 0
for _, s in ipairs(inputs) do
    for a in s:gmatch("%w%w%w%w%w%w%w%w%w%w%w%w%w%w%w%w%w%w%w%w%w%w%w%w[abcdefghijklmnopqrstuvwxyz]") do
        n2 = n2 + 1
    end
end
assert(n2 == 3)

-- 3. Multi-capture gmatch with fewer bound variables and unused variables.
local pairs_str = (("x"):rep(32) .. "-" .. ("y"):rep(48) .. "-" .. ("z"):rep(24) .. ";"):rep(5)
local n3 = 0
local kept_len = 0
for a in pairs_str:gmatch("(%w+)-(%w+)-(%w+)") do
    n3 = n3 + 1
    kept_len = kept_len + #a
end
assert(n3 == 5 and kept_len == 160)

local n4 = 0
for _ in pairs_str:gmatch("(%w+)-(%w+)-(%w+)") do
    n4 = n4 + 1
end
assert(n4 == 5)

-- 4. Position + unused string capture mix.
local pos_sum = 0
for p, _, q in pairs_str:gmatch("()(%w+)()") do
    pos_sum = pos_sum + (q - p)
end
assert(pos_sum == 5 * (32 + 48 + 24))

-- 5. string.find / string.match discarding long captures.
local big = ("a"):rep(40) .. "-" .. ("b"):rep(64)
local i1, j1 = string.find(big, "(%w+)-(%w+)")
assert(i1 == 1 and j1 == 105)
local m1 = string.match(big, "(%w+)-(%w+)")
assert(#m1 == 40)

print("edge_gmatch_unused_captures_ok", n1, n2, n3, n4, pos_sum, i1, j1, #m1)
