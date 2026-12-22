-- A callback that runs many times makes new objects each time.
local t = {5, 3, 1, 2, 4}
local made = {}
table.sort(t, function(a, b)
  local pair = {a, b}
  made[#made + 1] = pair
  return pair[1] < pair[2]
end)
print(#made > 3, made[1] ~= made[2], made[1][1] ~= made[2][1] or made[1][2] ~= made[2][2], table.concat(t, " "))
local n = 0
local fs = {}
table.sort(t, function(a, b) n = n + 1; local k = n; fs[n] = function() k = k + 1; return k end; return a > b end)
print(fs[1]() ~= fs[2](), fs[1](), table.concat(t, " "))
print((string.gsub("abc", "%w", function(c) local x = {c}; made[#made + 1] = x; return x[1] .. "." end)), made[#made] ~= made[#made - 1], made[#made - 1][1])
