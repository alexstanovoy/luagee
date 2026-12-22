-- One character of a string, at every kind of position.
local short, inline, long = "abcde", ("0123456789"):rep(3), ("xyz "):rep(30)
for _, s in ipairs { "", "a", short, inline, long } do
  local seen = {}
  for i = -#s - 2, #s + 2 do seen[#seen + 1] = s:sub(i, i) end
  print(#s, table.concat(seen, "|"))
end

local far = { 2 ^ 31 - 1, 2 ^ 31, 2 ^ 31 + 1, 2 ^ 32 - 1, 2 ^ 32, 2 ^ 32 + 1, 2 ^ 32 + 2, 2 ^ 53, -2 ^ 31, -2 ^ 31 - 1, -2 ^ 32 + 2, 1e300, 1 / 0, 0 / 0 }
for _, i in ipairs(far) do
  print(i, short:sub(i, i), short:byte(i), short:sub(i), #short:sub(1, i), #short:sub(i, 3))
end
for i = 2 ^ 31 - 2, 2 ^ 31 + 1 do print(i, short:sub(i, i), short:byte(i), short:sub(-i, i)) end
for i = -2 ^ 31 - 1, -2 ^ 31 + 1 do print(i, short:sub(i, i), short:byte(i), short:sub(i, -i)) end
for i = 1, 3, 0.5 do print(i, short:sub(i, i)) end
print(short:sub("2", "2"), short:sub("-1", "-1"), ("x"):sub(1, 1) == "x", short:sub(3, 3) == "c")
print(pcall(function(i) return short:sub(i, i) end, "x"))
print(pcall(function(i) return short:sub(i, i) end))
print(pcall(function(s, i) return s:sub(i, i) end, 12345, 2))

-- Counted, compared, and used as keys.
local vowels, counts = { a = true, e = true }, {}
local n = 0
for i = 1, #long do
  local c = long:sub(i, i)
  if c == "x" or c == " " then n = n + 1 end
  counts[c] = (counts[c] or 0) + 1
end
for i = 1, #short do if vowels[short:sub(i, i)] then n = n + 100 end end
print(n, counts.x, counts.y, counts.z, counts[" "], counts[""])
