local l1, l2, l3, l4 = getfenv(1), getfenv(2), getfenv(3), getfenv(4)
-- Inside pcall(setfenv, N, {}): 1=pcall, 2=probe_mod, 3=require/dofile (C), 4=outer pcall (C)
local s3_ok = pcall(setfenv, 3, {})
local s4_ok = pcall(setfenv, 4, {})
return { l1 = l1, l2 = l2, l3 = l3, l4 = l4, s3_ok = s3_ok, s4_ok = s4_ok }
