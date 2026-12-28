-- expect: limit fuel_per_call
-- limits: string_length=50000 fuel=4000
-- contract: in_contract
-- Repeated large string.gsub replacement hitting string_length overflow charges incremental copy fuel.

local repl = string.rep("a", 40000)
print("start")
local ok = pcall(string.gsub, "xx", ".", repl)
print("after", ok)
