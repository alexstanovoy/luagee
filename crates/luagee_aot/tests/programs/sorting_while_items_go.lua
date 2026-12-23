-- Items that leave the table while it is sorted are held by the sort alone, and still end where they belong.

-- What is made here stays, so that it takes the place of whatever went.
local trash = {}
local function collect()
    collectgarbage()
    for _ = 1, 40 do trash[#trash + 1] = { v = -1, tag = "junk" } end
end
local function tags(t)
    local out = {}
    for i = 1, #t do out[i] = tostring(t[i] and t[i].tag) end
    return table.concat(out, ",")
end
local values = { 4, 5, 3, 1, 2, 9, 7, 8, 6 }

-- At each comparison in turn all items are replaced by others like them, by a known function and by one behind a value.
local sorts = { table.sort, function(t, less) return table.sort(t, less) end }
for which, sort in ipairs(sorts) do
    for size = 2, #values, 3 do
        for at = 1, 12 do
            local t, n = {}, 0
            for i = 1, size do t[i] = { v = values[i], tag = "item" .. values[i] } end
            collect()
            sort(t, function(a, b)
                n = n + 1
                if n == at then
                    for i = 1, size do t[i] = { v = t[i].v, tag = "new" .. t[i].v } end
                    collect()
                end
                return a.v < b.v
            end)
            print(which, size, at, tags(t))
        end
    end
end

-- By `__lt`.
for at = 1, 8 do
    local t, n, size = {}, 0, 6
    local meta = {
        __lt = function(a, b)
            local x, y = a.v, b.v
            n = n + 1
            if n == at then
                for i = 1, size do t[i] = { v = t[i].v, tag = "new" .. t[i].v } end
                for i = 1, size do setmetatable(t[i], getmetatable(a)) end
                collect()
            end
            return x < y
        end,
    }
    for i = 1, size do t[i] = setmetatable({ v = values[i], tag = "item" .. values[i] }, meta) end
    collect()
    table.sort(t)
    print(at, tags(t))
end

-- A sort inside of the order of another, and one whose order fails.
local outer = { { 3, 1, 2 }, { 9, 7, 8 }, { 6, 4, 5 } }
table.sort(outer, function(a, b)
    local x, y = { unpack(a) }, { unpack(b) }
    table.sort(x, function(p, q) collect() return p < q end)
    table.sort(y)
    return x[1] < y[1]
end)
print(outer[1][1], outer[2][1], outer[3][1])
for i = 1, 3 do
    local t = { { v = 3 }, { v = 1 }, { v = 2 } }
    print(i, pcall(table.sort, t, function(a, b) collect() if a.v == i then error("at " .. i, 0) end return a.v < b.v end))
end
print(#trash)
