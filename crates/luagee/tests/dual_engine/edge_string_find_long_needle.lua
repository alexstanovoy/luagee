-- expect: ok
-- limits: memory=524288
-- contract: in_contract
-- gc_stress: no
-- Plain string.find with a needle longer than the haystack must return nil without admitting a KMP table.

local needle = string.rep("n", 131072)
assert(string.find("a", needle, 1, true) == nil)
assert(string.find("abc", needle, 2, true) == nil)
assert(string.find("", needle, 1, true) == nil)
print("ok", #needle)
