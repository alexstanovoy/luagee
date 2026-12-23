-- An order may be asked about nil: items leave while the sort runs, or never were there.
local t = { 5, 3, 2, 1, 4, 6 }
local removed, saw = false, 0
print(pcall(function()
    table.sort(t, function(a, b)
        if not removed then
            removed = true
            for _ = 1, 5 do table.remove(t) end
        end
        if a == nil or b == nil then saw = saw + 1 return false end
        return a < b
    end)
end))
print(removed, saw, type(t[1]))

local names, gone = { "d", "a", "c", "b", "e" }, 0
local ok, message = pcall(table.sort, names, function(a, b)
    if gone == 0 then for i = 2, 5 do names[i] = nil end end
    gone = gone + 1
    local x, y = type(a), type(b)
    if x == "nil" or y == "nil" then return x == "string" and y == "nil" end
    return a < b
end)
print(ok, ok or message, gone, names[1])

local meta = {}
local items, seen = {}, {}
meta.__lt = function(a, b)
    seen[#seen + 1] = tostring(a and a.n) .. "<" .. tostring(b and b.n)
    if #seen == 1 then for i = 1, 4 do items[i] = i % 2 == 0 and items[i] or nil end end
    return (a and a.n or 0) < (b and b.n or 0)
end
for i = 1, 5 do items[i] = setmetatable({ n = 6 - i }, meta) end
print(pcall(table.sort, items))
print(table.concat(seen, " "))
print(pcall(table.sort, { 3, 1, nil, 2, 5, nil, nil, 4 }, function(a, b) return (a or 0) < (b or 0) end))
