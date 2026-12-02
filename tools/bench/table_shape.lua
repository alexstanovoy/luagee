local new, clear = require("table.new"), require("table.clear")
local clone, nkeys, isarray = require("table.clone"), require("table.nkeys"), require("table.isarray")
local t, sum = new(8, 1), 0
for i = 1, 250000 do
    for j = 1, 8 do t[j] = i + j end
    local copy = clone(t)
    assert(isarray(copy))
    t.extra = i
    assert(not isarray(t))
    sum = (sum + nkeys(t) * copy[8]) % 1000000007
    clear(t)
end
print(sum)
