-- expect: ok
-- contract: observes_gc
-- Invalid long collectgarbage option raises the same argument error across engines.

local bad_opt = string.rep("z", 4096)
local gok, gerr = pcall(collectgarbage, bad_opt)
assert(gok == false and string.find(gerr, "invalid option", 1, true), tostring(gerr))
print("ok")
