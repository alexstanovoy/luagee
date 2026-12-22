-- Objects of every kind in numbers that rise and fall: those within reach stay as they were, the others are collected.
local state = 1
local function random(n)
  state = state * 16807 % 2147483647
  return state % n + 1
end

local numbers_of_texts = {}
for i = 1, 1000 do numbers_of_texts["text number " .. i] = i end

-- What makes an object of each kind that knows a number and another object, and what asks it for them.
local kinds = {
  { function(i, other) return { value = i, other = other } end, function(t) return t.value, t.other end },
  { function(i, other)
    local t = { a = i, other = other }
    if i % 2 == 0 then t.b, t.c, t.d, t.e, t.f, t.g, t.h, t.i = 1, 2, 3, 4, 5, 6, 7, 8 end
    return t
  end, function(t)
    return t.a + (t.b or 0) + (t.c or 0) + (t.d or 0) + (t.e or 0) + (t.f or 0) + (t.g or 0) + (t.h or 0) + (t.i or 0), t.other
  end },
  { function(i, other)
    local items = {}
    for k = 1, i % 40 + 1 do items[k] = i end
    items[#items + 1] = other or false
    return items
  end, function(items) return items[1], items[#items] end },
  -- Tables whose keys are listed never meet those above, which would then have no fixed places for their fields.
  { function(i, other)
    local t = { ["key " .. i % 100] = i, [other or 1] = "other" }
    return function()
      local value, key
      for k, v in pairs(t) do
        if v == "other" then key = k else value = v end
      end
      return value, key
    end
  end, function(f) return f() end },
  { function(i, other) return function() i = i + 1 return i, other end end, function(f) return f() end },
  { function(i, other)
    return coroutine.wrap(function()
      while true do coroutine.yield(i, other) end
    end)
  end, function(f) return f() end },
  { function(i) return "text number " .. i end, function(text) return numbers_of_texts[text] end },
  { function(i) return "a text too long to be kept only once, " .. i end, function(text) return #text end },
  { function(i, other)
    local proxy = newproxy(true)
    getmetatable(proxy).__call = function() return i, other end
    return proxy
  end, function(proxy) return proxy() end },
}

local objects, numbers = {}, {}

local function put(place)
  local kind, from = random(#kinds), random(2 * #objects + 1)
  objects[place] = { kind = kind, object = kinds[kind][1](random(1000), objects[from]) }
  numbers[place] = random(1000)
end

local function sum()
  local total = 0
  for i = 1, #objects do
    local entry, factor = objects[i], numbers[i]
    while type(entry) == "table" and entry.kind and factor > 0 do
      local value, other = kinds[entry.kind][2](entry.object)
      total = (total + factor * value) % 1000003
      entry, factor = other, factor - 1
    end
  end
  return total
end

local function change(size, steps)
  for i = #objects, size + 1, -1 do objects[i], numbers[i] = nil, nil end
  for i = #objects + 1, size do put(i) end
  for _ = 1, steps do put(random(size)) end
end

collectgarbage()
local before = collectgarbage("count")
for _, size in ipairs({ 100, 1500, 20, 700, 2500, 1, 300, 40 }) do
  change(size, 400)
  print(size, sum())
end
change(0, 0)
collectgarbage()
print(#objects, collectgarbage("count") - before < 300)
