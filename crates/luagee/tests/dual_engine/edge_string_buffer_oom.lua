-- expect: limit memory
-- limits: memory=524288
-- contract: in_contract
-- gc_stress: no
-- string.buffer growth hitting a tight memory ceiling cleanly raises Limit::Memory identically across engines.

local buffer = require("string.buffer")
local b = buffer.new()
local block = string.rep("B", 65536)
for _ = 1, 16 do
    b:put(block)
end
print("UNREACHABLE", #b)
