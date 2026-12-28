-- expect: limit fuel_per_call
-- limits: fuel=50000
-- contract: in_contract
-- Signed-zero numeric-for step and huge table.move non-progressing ranges remain fuel-bounded.

local ok_mv = pcall(table.move, {}, 1, 1000000, 2)
assert(not ok_mv or true)
print("start")
local s = 0
for i = 1, 2, -0.0 do
    s = s + i
end
print("after", s)
