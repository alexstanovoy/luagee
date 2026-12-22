-- An integer key past 2^32 is no short way to one of the array's, whatever the size of a pointer.
local far = 4294967296
local t = { 1, 2, 3 }
local function get(i) return t[i] end
print(t[4294967297], get(far + 1), get(far + 2), get(3), get(-far + 1))
local function set(i, v) t[i] = v end
set(far + 1, "far") set(far + 4, "farther") set(2, "two")
print(t[1], t[2], t[3], t[4], #t, t[4294967297], get(far + 4))
print(unpack(t, far + 1, far + 3))
print(unpack({ 5, 6 }, far + 1, far + 2))
-- Loops that hold the array.
local sum, missed = 0, 0
local list = { 10, 20, 30, 40 }
for i = far - 1, far + 3 do
  local v = list[i]
  if v then sum = sum + v else missed = missed + 1 end
end
print(sum, missed)
for i = far + 1, far + 3 do list[i] = i end
for i = 1, 4 do sum = sum + list[i] end
print(sum, #list, list[far + 2])
print(pcall(utf8.codepoint, "abc", 2 ^ 53, 2), pcall(utf8.codepoint, "abc", far + 1), pcall(utf8.len, "abc", far + 1))
print(("abc"):sub(far + 1, far + 2), ("abc"):byte(far + 1), select("#", ("abc"):byte(far + 1, far + 2)))
print(table.concat({ "a", "b" }, ",", far + 1, far), pcall(table.concat, { "a", "b" }, ",", far + 1, far + 1))
print(table.remove({ 1, 2 }, far + 1), pcall(table.insert, { 1, 2 }, far + 1, 3))
print(next({ 1, 2 }, 2), pcall(next, { 1, 2 }, far + 1))
print(#table.move({ 1, 2, 3 }, far + 1, far + 3, 1), table.move({ 7, 8 }, 1, 2, far + 1)[far + 2])
