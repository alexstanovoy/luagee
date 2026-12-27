-- Large live heap (> 8,192 objects): field reads/writes across 20,000 live tables and calls across 20,000 live closures.
local N = 20000
local tables = {}
local closures = {}
for i = 1, N do
    tables[i] = { x = i, y = i % 97 }
    local k = i % 89
    closures[i] = function(v) return (v + k) % 1000000007 end
end
local tsum = 0
for r = 1, 60 do
    for i = 1, N do
        local t = tables[i]
        local x = t.x
        tsum = (tsum + x + t.y) % 1000000007
        t.x = (x + 1) % 65521
    end
end
local csum = 0
for r = 1, 60 do
    for i = 1, N do
        csum = closures[i](csum)
    end
end
print(tsum, csum)
