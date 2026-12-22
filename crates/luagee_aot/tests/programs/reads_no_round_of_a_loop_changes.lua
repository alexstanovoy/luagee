-- A table read whose table and key stay the same may be made once, before the loop, but only when nothing in the loop
-- can change what it gives.

local function show(...)
  local parts = {}
  for i = 1, select("#", ...) do parts[i] = tostring((select(i, ...))) end
  print(table.concat(parts, " "))
end

local function grid(width, height, fill)
  local rows = {}
  for y = 1, height do
    rows[y] = {}
    for x = 1, width do rows[y][x] = fill(x, y) end
  end
  return rows
end

-- Rows read in every round of the inner loop; nothing is stored to the rows' table.
do
  local from, to = grid(40, 30, function(x, y) return (x * y) % 7 end), grid(40, 30, function() return 0 end)
  for y = 2, 29 do
    for x = 2, 39 do
      to[y][x] = from[y - 1][x] + from[y + 1][x] + from[y][x - 1] + from[y][x + 1]
    end
  end
  local sum = 0
  for y = 1, 30 do for x = 1, 40 do sum = sum * 3 % 1000003 + to[y][x] end end
  show("grid", sum)
end

-- The row is replaced in the middle of the loop, under the same key.
do
  local rows = grid(20, 3, function(x) return x end)
  local y, sum = 2, 0
  for x = 1, 20 do
    sum = sum + rows[y][x]
    if x == 10 then rows[2] = grid(20, 1, function(i) return i * 100 end)[1] end
  end
  show("replaced", sum)
end

-- The same through another name of the table, and under a key only known at run time.
do
  local rows = grid(20, 3, function(x) return x end)
  local alias, key = rows, tonumber("2")
  local y, sum = 2, 0
  for x = 1, 20 do
    sum = sum + rows[y][x]
    if x == 5 then alias[key] = rows[3]; rows[3][6] = 1000 end
  end
  show("alias", sum)
end

-- By a function the loop calls.
do
  local state = { row = { 1, 2, 3, 4 } }
  local function swap(i) if i == 2 then state.row = { 10, 20, 30, 40 } end end
  local sum = 0
  for i = 1, 4 do sum = sum + state.row[i]; swap(i) end
  show("called", sum)
end

-- By what a metatable does.
do
  local state = { row = { 1, 2, 3, 4 } }
  local watcher = setmetatable({}, { __newindex = function(_, i) if i == 2 then state.row = { 10, 20, 30, 40 } end end })
  local sum = 0
  for i = 1, 4 do sum = sum + state.row[i]; watcher[i] = i end
  local adder = setmetatable({}, { __add = function(_, i) if i == 2 then state.row = { 5, 6, 7, 8 } end return i end })
  for i = 1, 4 do sum = sum + state.row[i]; sum = sum + (adder + i) end
  show("metamethods", sum)
end

-- The variables themselves change: the table's, and the key's.
do
  local rows = grid(6, 6, function(x, y) return x * 10 + y end)
  local row, k, seen = rows[1], 1, {}
  for i = 1, 6 do
    seen[#seen + 1] = row[k]
    if i == 2 then row = rows[4] end
    if i % 2 == 0 then k = k + 1 end
  end
  show("variables", table.concat(seen, " "))
end

-- No rounds, or a test that leaves before the read: what cannot be read is not.
do
  local missing
  local count = 0
  for _ = 1, 0 do count = count + missing.field end
  while true do
    if not missing then break end
    count = count + missing.field
  end
  local function lengths(list, n)
    local sum = 0
    for i = 1, n do sum = sum + #list.items[i] end
    return sum
  end
  show("nothing", count, lengths({ items = { "a", "bcd" } }, 2), lengths({}, 0), pcall(lengths, {}, 1))
end

-- A value that is not there stays not there, and one that comes is seen.
do
  local options, found = {}, 0
  for i = 1, 5 do
    if options.limit then found = found + 1 end
    if i == 3 then options.limit = true end
  end
  local names = {}
  for i = 1, 5 do
    if names.x == nil then found = found + 10 end
    names[({ "a", "b", "x", "c", "d" })[i]] = i
  end
  show("absent", found)
end

-- What `__index` leads to: a class's field, changed in the class, in the object, and by changing `__index`.
do
  local Base = { step = 1 }
  local Class = setmetatable({ size = 2 }, { __index = Base })
  local meta = { __index = Class }
  local object = setmetatable({}, meta)
  local seen = {}
  for i = 1, 3 do seen[#seen + 1] = object.step + object.size end
  for i = 1, 3 do seen[#seen + 1] = object.step; if i == 1 then Base.step = 5 end end
  for i = 1, 3 do seen[#seen + 1] = object.size; if i == 2 then Class.size = 7 end end
  for i = 1, 3 do seen[#seen + 1] = object.size; if i == 1 then object.size = 9 end end
  object.size = nil
  for i = 1, 3 do seen[#seen + 1] = object.step; if i == 1 then meta.__index = { step = 100, size = 200 } end end
  show("inherited", table.concat(seen, " "))
end

-- Every kind of loop.
do
  local limits = { low = 3, high = 8, by = { step = 2 } }
  local i, sum = 0, 0
  while i < limits.high do i = i + limits.by.step; sum = sum + limits.low end
  repeat i = i - limits.by.step; sum = sum + i until i <= limits.low
  for _, v in ipairs({ 5, 6, 7 }) do sum = sum + v * limits.by.step end
  for _, v in pairs({ 8, 9 }) do sum = sum + v * limits.by.step; if v == 8 then limits.by = { step = 3 } end end
  for word in string.gmatch("a bb ccc", "%a+") do sum = sum + #word * limits.by.step end
  local n = 0
  ::again::
  n = n + limits.by.step
  if n < 10 then limits.by = { step = n }; goto again end
  show("kinds", sum, n)
end

-- Inside coroutines others run between rounds.
do
  local shared = { factor = 2 }
  local worker = coroutine.wrap(function()
    local sum = 0
    for i = 1, 4 do sum = sum + i * shared.factor; coroutine.yield(sum) end
  end)
  local seen = {}
  for i = 1, 4 do seen[i] = worker(); shared.factor = shared.factor + 1 end
  show("coroutine", table.concat(seen, " "))
end

-- Values only the table keeps alive are there after collections.
do
  local store = { list = {} }
  for i = 1, 200 do store.list[i] = { tostring(i) } end
  local length = 0
  for i = 1, 200 do
    local garbage = {}
    for k = 1, 50 do garbage[k] = { k } end
    length = length + #store.list[i][1]
  end
  show("kept", length)
end
