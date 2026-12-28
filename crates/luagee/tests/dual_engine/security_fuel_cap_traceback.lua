-- expect: limit fuel_per_call
-- limits: string_length=200000 fuel=25000
-- contract: in_contract
-- Repeated debug.traceback with a huge message charges copy fuel before string_length overflow.

local big = string.rep("x", 200000)
print("start")
for i = 1, 50 do
    pcall(debug.traceback, big)
end
print("after")
