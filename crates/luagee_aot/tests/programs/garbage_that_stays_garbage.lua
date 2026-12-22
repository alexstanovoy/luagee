-- What a dead object referred to is garbage as well, whatever takes its place: a collection brings the memory in use
-- back to what the program keeps.
local function node()
  return { a = 1, b = 2, c = 3, d = 4, e = 5, f = 6, g = 7, h = 8, i = 9, j = 10, next = nil, last = nil }
end

-- The oldest leads to all the others, and objects made later take the oldest places first.
local function chain(length)
  local first = node()
  local last = first
  for _ = 2, length do
    last.next = node()
    last = last.next
  end
  return first
end

local function length(first)
  local count = 0
  while first do
    count = count + 1
    first = first.next
  end
  return count
end

-- Whether fifty objects made where a long chain was keep only themselves.
local function keep_themselves(make)
  local nodes = length(chain(3000))
  collectgarbage()
  local before = collectgarbage("count")
  local kept = {}
  for i = 1, 50 do
    kept[i] = make(i)
  end
  collectgarbage()
  return nodes, #kept, collectgarbage("count") - before < 100
end

print("tables without anything", keep_themselves(function() return {} end))
print("tables with a field", keep_themselves(function(i) return { value = i } end))
print("tables with an item", keep_themselves(function(i) return { i } end))
print("tables with a key", keep_themselves(function(i) return { [i * 100] = i } end))
print("tables with many fields", keep_themselves(function() return node() end))
print("tables with a metatable", keep_themselves(function(i) return setmetatable({ i }, { __index = kept }) end))
print("functions", keep_themselves(function(i) return function() i = i + 1 return i end end))
print("strings", keep_themselves(function(i) return "a text long enough to be an object: " .. i end))
print("userdata", keep_themselves(function() return newproxy(true) end))
print("coroutines", keep_themselves(function(i) return coroutine.create(function() return i end) end))
