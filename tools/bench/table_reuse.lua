local new, clear = require("table.new"), require("table.clear")
local t, sum = new(16, 2), 0
for i = 1, 500000 do
    for j = 1, 16 do t[j] = i + j end
    t.total = t[1] + t[16]
    sum = (sum + t.total) % 1000000007
    clear(t)
    assert(next(t) == nil)
end
print(sum)
