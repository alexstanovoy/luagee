-- table.sort with functions that are known when compiled: they may recurse, fail, count, and contradict themselves.
local function depth(n) if n == 0 then return 0 end return 1 + depth(n - 1) end
local list = {5, 3, 8, 1, 9, 2, 7, 4, 6, 0}
table.sort(list, function(a, b) return depth(a * 100) < depth(b * 100) end)
print(table.concat(list, " "))
for _ = 1, 50 do table.sort(list, function(a, b) return a > b end) table.sort(list, function(a, b) return a < b end) end
print(table.concat(list, " "))
local calls = 0
table.sort(list, function(a, b) calls = calls + 1 return a > b end)
print(calls, table.concat(list, " "))
print(pcall(table.sort, {3, 2, 1, 5, 4}, function(a, b) return true end))
print(pcall(function() table.sort({3, 2, 1}, function(a, b) error("compared " .. a .. " and " .. b) end) end))
print(pcall(function() table.sort({3, "2", 1}) end))
print(pcall(function() table.sort({3, 2, 1}, 5) end))
local rows = {}
for i = 1, 40 do rows[i] = {key = i * 7 % 11, at = i} end
table.sort(rows, function(a, b) if a.key ~= b.key then return a.key < b.key end return a.at < b.at end)
local text = {}
for i, row in ipairs(rows) do text[i] = row.key .. ":" .. row.at end
print(table.concat(text, " "))
local words = {"pear", "Apple", "fig", "apple", "Fig", "banana"}
table.sort(words) print(table.concat(words, " "))
table.sort(words, function(a, b) return a:lower() .. a < b:lower() .. b end) print(table.concat(words, " "))
local by_method = setmetatable({}, {__index = {less = function(self, a, b) return a % 10 < b % 10 end}})
local tens = {21, 13, 35, 42, 54} table.sort(tens, function(a, b) return by_method:less(a, b) end) print(table.concat(tens, " "))
