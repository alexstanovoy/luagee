-- A queue keeps its items in a list until the list is half empty in front. When it moves them shows in `#`, in where
-- `table.insert` adds and in the order of `pairs`: so it must depend on nothing but what the program did with the queue,
-- not on how much room its storage had from the start, nor on what a dead table left behind.
local clone, new = require("table.clone"), require("table.new")

local function listed(t)
  local all = {}
  for k, v in pairs(t) do all[#all + 1] = tostring(k) .. "=" .. tostring(v) end
  return table.concat(all, " ")
end

-- Items go in behind and out in front, `width` of them at a time; the length is told after each step.
local function slide(queue, from, width)
  local lengths = {}
  for i = from, 70 do
    queue[i] = i
    queue[i - width] = nil
    lengths[#lengths + 1] = #queue
  end
  return table.concat(lengths, " ") .. " | " .. listed(queue)
end

local function inserted()
  local queue, first = {}, 1
  for i = 1, 30 do
    table.insert(queue, "item" .. i)
    if i > 4 then
      queue[first] = nil
      first = first + 1
    end
  end
  return #queue .. " | " .. listed(queue)
end

-- The queue of "Programming in Lua", its ends kept beside its items.
local function pushed()
  local queue = { first = 1, last = 0 }
  local function push(value)
    queue.last = queue.last + 1
    queue[queue.last] = value
  end
  for i = 1, 4 do push(i) end
  for i = 5, 19 do
    push(i)
    queue[queue.first] = nil
    queue.first = queue.first + 1
  end
  return listed(queue)
end

-- An item is given again under a name that was among the items when they moved.
local function given_again(list)
  for i = #list + 1, 18 do
    list[i] = i
    list[i - 5] = nil
  end
  list.name = "x"
  list[3] = "three"
  list[19] = 19
  return #list .. " | " .. listed(list)
end

-- A long list moves, is emptied and filled from its start.
local function refilled()
  local list = {}
  for i = 1, 128 do list[i] = i end
  for i = 1, 100 do list[i] = nil end
  list[129] = 129
  local moved = #list
  for k in pairs(list) do list[k] = nil end
  return moved .. " | " .. slide(list, 1, 4)
end

local function empty() return {} end
local function pack(...) return { ... } end
local function five() return 1, 2, 3, 4, 5 end
local function grown()
  local list = {}
  for i = 1, 5 do list[i] = i end
  return list
end

-- What is equal when it begins stays equal, wherever it came from.
local function same(what, makes, work, ...)
  local wanted, others = work(makes[1](), ...), 0
  for i = 2, #makes do
    if work(makes[i](), ...) ~= wanted then others = others + 1 end
  end
  print(what, others, wanted)
end

local function all(when)
  print(when)
  for _, width in ipairs({ 3, 4, 7, 9 }) do
    same("nothing in it", {
      empty, pack,
      function() return new(5, 0) end, function() return new(9, 0) end, function() return new(16, 0) end,
      function() return new(40, 0) end, function() return clone({}) end,
    }, slide, 1, width)
  end
  local of_five = {
    grown, function() return { 1, 2, 3, 4, 5 } end, function() return { five() } end, function() return { 1, 2, 3, select(4, five()) } end,
    function() return pack(1, 2, 3, 4, 5) end, function() return clone({ 1, 2, 3, 4, 5 }) end,
    function() local list = new(20, 0) for i = 1, 5 do list[i] = i end return list end,
  }
  same("five in it", of_five, slide, 6, 5)
  same("given again", of_five, given_again)
  print("inserted", inserted())
  print("pushed", pushed())
  print("refilled", refilled())
end

local function garbage(count, size)
  local last
  for _ = 1, count do
    last = {}
    for k = 1, size do last[k] = k end
  end
  for i = 1, count do last = { i, i, i, i, i } end
end

all("before any collection")
garbage(300, 12)
collectgarbage()
all("after one")
for _ = 1, 3 do
  garbage(40, 5)
  garbage(20, 40)
  collectgarbage()
end
all("after more")

-- The same work again and again, with garbage in between and nobody who asks for a collection.
local wanted, others = inserted(), 0
for _ = 1, 20 do
  garbage(400, 9)
  if inserted() ~= wanted then others = others + 1 end
end
print("other ends", others)
