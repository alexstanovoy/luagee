-- A constructor stores its fields one after another: of a key given twice the last value stays, be it nil.
local function show(name, t)
  local keys = {}
  for k, v in pairs(t) do keys[#keys + 1] = tostring(k) .. "=" .. tostring(v) end
  print(name, #t, table.concat(keys, " "))
end
local function read(t) return t.a, t.b, t.c, t[1], t[2], t[true] end
local function name(k) return k end

-- Fields that are read by name only.
print(({ a = 1, a = nil }).a)
print(({ a = 1, a = false, a = nil }).a)
print(({ a = 1, a = nil, a = 2 }).a, ({ a = nil, a = 3 }).a)
print(({ a = 1, "item", b = function() end, a = nil }).a)
local kept = { a = 0, b = function() return "b" end, "item", b = nil }
print(kept.a, kept.b, kept[1], pcall(function() return kept.b() end))
local object = setmetatable({ a = false, "7", 2.5, c = "7", a = nil }, { __index = { a = "behind" } })
print(object.a, object.c, object[1], object[2])
local function make(x) return { a = x, b = x, a = nil } end
print(make(1).a, make(1).b, make(nil).b)
for i = 1, 3 do
  local t = { a = i, b = i, b = nil, c = { a = i, a = nil } }
  print(t.a, t.b, t.c.a)
end

-- The same through keys known when the program runs.
print(read({ [name("a")] = 1, a = nil, b = 2 }))
print(read({ a = 1, [name("a")] = nil, b = 2 }))
print(read({ [name("a")] = 1, [name("a")] = nil, [name("b")] = 2 }))
show("names", { [name("a")] = 1, b = 2, a = nil, c = 3 })
show("again", { a = 1, b = 2, a = nil, c = 3, a = 4 })
show("late", { a = nil, b = 1, a = 2 })

-- Items and numbers.
show("number", { [1] = "a", [1] = nil })
show("item", { "a", [1] = nil })
show("before", { [1] = "a", nil })
show("beside", { [1] = "a", nil, "b" })
show("after", { "a", "b", [2] = nil, "c" })
show("second", { [2] = "a", "b", nil })
show("float", { [name(1)] = "a", [1.5] = "b", [1.5] = nil, nil })
show("bool", { [true] = 1, [false] = 2, [true] = nil })
show("list", { [2] = "a", b = 1, name("x"), name(nil) })
print(read({ [name(true)] = 1, [name(2)] = 2, [true] = nil, [2] = nil }))

-- A constructor large enough to be data.
local large = {
  a = 1, b = 2, c = 3, d = 4, e = 5, f = 6, g = 7, h = 8, i = 9, j = 10, k = 11, l = 12, m = 13, n = 14, o = 15,
  p = 16, q = 17, r = 18, s = 19, t = 20, u = 21, v = 22, w = 23, x = 24, y = 25, z = 26,
  a = nil, b = "b", c = nil, d = false, e = name("e"), f = name(nil), g = { g = 1, g = nil }, h = nil, h = "h",
}
print(large.a, large.b, large.c, large.d, large.e, large.f, large.g.g, large.h, large.i, large.z)
show("large", {
  a = 1, b = 2, c = 3, d = 4, e = 5, f = 6, g = 7, h = 8, i = 9, j = 10, k = 11, l = 12, m = 13, n = 14, o = 15,
  p = 16, q = 17, r = 18, s = 19, t = 20, u = 21, v = 22, w = 23, x = 24, y = 25, z = 26,
  a = nil, b = "b", c = nil, d = false, e = name("e"), f = name(nil), h = nil, h = "h",
})
show("numbers", {
  [1] = 1, [2] = 2, [3] = 3, [4] = 4, [5] = 5, [6] = 6, [7] = 7, [8] = 8, [9] = 9, [10] = 10, [11] = 11, [12] = 12,
  [13] = 13, [14] = 14, [15] = 15, [16] = 16, [17] = 17, [18] = 18, [19] = 19, [20] = 20, [21] = 21, [22] = 22,
  [22] = nil, [3] = nil, [4] = "four", [21] = nil, [21] = "last",
})
