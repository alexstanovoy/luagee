-- expect: limit memory
-- limits: memory=524288
-- contract: in_contract
-- gc_stress: no
-- string.rep exceeding a tight memory cap must refuse allocation with Limit::Memory identically across engines.

local s = string.rep("x", 1048576)
print("UNREACHABLE", #s)
