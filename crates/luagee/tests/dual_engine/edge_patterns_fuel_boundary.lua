-- expect: limit fuel_per_call
-- limits: fuel=3000
-- contract: in_contract
-- Pattern backtracking fuel boundary parity: both interpreter and AOT exhaust exact 3000 fuel identically.

local s = string.rep("a", 60) .. "b"
local pat = "a*a*a*a*a*a*a*c"
local r = string.find(s, pat)
print("UNREACHABLE", r)
