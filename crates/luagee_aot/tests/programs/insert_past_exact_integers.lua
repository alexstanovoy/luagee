-- `table.insert` with positions past 2^51 or non-numeric strings keeps exact keys when iterated.
local function dump(label, t)
  local items = {}
  for k, v in pairs(t) do
    items[#items + 1] = string.format("%.14g=%s", k, tostring(v))
  end
  table.sort(items)
  print(label, table.concat(items, " "))
end

local t1 = {}
table.insert(t1, 2 ^ 60, 3)
dump("pow60", t1)
for k, v in pairs(t1) do
  print("pow60_raw", k, v)
end

local t2 = {}
table.insert(t2, 2 ^ 52, "a")
table.insert(t2, 1, "b")
dump("pow52", t2)

-- String position coerced to a large integer.
local t3 = {}
table.insert(t3, "1152921504606846976", "str")
dump("str_pos", t3)

-- Negative exact position.
local t4 = {}
table.insert(t4, -5, "neg")
for k, v in pairs(t4) do
  local sq = math.sqrt(k)
  print("neg", k, k < 0, sq ~= sq, v)
end

-- Large negative key alongside `table.insert`, plus `table.foreach` and `table.clone`.
local t5 = {}
local never = false
if never then
  table.insert(t5, -2 ^ 60, "far_neg")
end
t5[-2 ^ 60] = "far_neg"
table.insert(t5, 2 ^ 60, "far_pos")
dump("both", t5)
local seen = {}
table.foreach(t5, function(k, v)
  seen[#seen + 1] = string.format("%.14g=%s", k, tostring(v))
end)
table.sort(seen)
print("foreach", table.concat(seen, " "))
local clone = require("table.clone")(t5)
dump("clone", clone)

-- Fractional position within exact integer range stays accurate.
local t6 = {}
table.insert(t6, 2.7, "frac")
dump("frac", t6)

-- Dynamic position passed through a helper.
local function put(t, pos, val)
  table.insert(t, pos, val)
end
local t7 = {}
put(t7, 1, "one")
put(t7, 2 ^ 55, "far")
dump("dyn", t7)
