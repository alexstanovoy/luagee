-- Large constructors become data: each evaluation still makes new tables, with the computed parts in their places.
local function hero(name, level, skills)
  return {
    name = name, level = level, hp = 200 + level * 20, mana = 75, speed = 300, armor = -1.5, melee = true, hidden = false,
    attributes = {strength = 20, agility = 15, intelligence = 18, growth = {2.5, 1.5, 3}},
    items = {"boots", "wand", nil, "blade"}, skills = skills, ["with space"] = "x", [10] = "ten", [-1] = "minus",
    deep = {a = {b = {c = {d = level}}}}, inf = math.huge,
  }
end
local function show(t, depth)
  local keys = {}
  for k in pairs(t) do keys[#keys + 1] = k end
  table.sort(keys, function(a, b) return tostring(a) < tostring(b) end)
  local parts = {}
  for i, k in ipairs(keys) do
    local v = t[k]
    parts[i] = tostring(k) .. "=" .. (type(v) == "table" and depth > 0 and show(v, depth - 1) or type(v) == "table" and "{}" or tostring(v))
  end
  return "{" .. table.concat(parts, ", ") .. "}"
end
local a, b = hero("axe", 3, {"call"}), hero("lina", 7)
print(show(a, 5)); print(show(b, 5))
a.attributes.strength = 99; a.items[1] = "none"; a.attributes.growth[4] = 4; a.deep.a.b.c.d = nil; a.name = nil
print(show(a, 5)); print(show(b, 5))
print(a.attributes ~= b.attributes, a.deep.a ~= b.deep.a, #a.items, #b.items)
local order = {}
for k in pairs(hero("x", 1)) do order[#order + 1] = tostring(k) end
print(table.concat(order, " "))
local list = {1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20}
local function doubled() local copy = {1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, #list, 18, 19, 20} for i = 1, #copy do copy[i] = copy[i] * 2 end return copy end
print(table.concat(doubled(), " ")); print(table.concat(doubled(), " ")); print(#list, list[20])
local nested = {{1, "a", true}, {2, "b", false}, {3, "c", nil}, {4, "d", {}}, {5, "e", {6, 7}}}
local sum = 0
for _, row in ipairs(nested) do sum = sum + row[1] + #row end
print(sum, nested[5][3][2], nested[3][3])
