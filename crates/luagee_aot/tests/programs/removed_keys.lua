-- A key whose value was set to nil stays known to its table until that is rebuilt: `next` goes on from it, and a name
-- that gets a value again is where it was. So is an object, as long as there is one; but nothing stays alive for it, and
-- no other object takes its place.
local function collect() collectgarbage() collectgarbage() end
local function name(i) return "the name of an entry, too long to be anything but an object: " .. i end

local function shown(t)
  local all = {}
  for k, v in pairs(t) do
    all[#all + 1] = (type(k) == "string" and k:match("%d+$") or type(k)) .. "=" .. (type(v) == "table" and "table" or tostring(v))
  end
  return table.concat(all, " ")
end

local modes = { "none", "k", "v", "kv" }
local function made(mode) return setmetatable({}, { __mode = mode ~= "none" and mode or nil }) end

-- Names, given again after a collection that found them without a value.
for _, mode in ipairs(modes) do
  for _, count in ipairs({ 3, 4, 7, 40 }) do
    local t = made(mode)
    for i = 1, count do t[name(i)] = i end
    t[name(1)], t[name(3)] = nil, nil
    collect()
    t[name(3)] = "again"
    t[name(1)] = "again"
    print("names", mode, count, shown(t))
  end
end

-- The same where the collection took the values.
for _, mode in ipairs({ "v", "kv" }) do
  local t, objects = made(mode), {}
  for i = 1, 6 do
    objects[i] = {}
    t[name(i)] = i % 2 == 0 and i or objects[i]
  end
  objects = nil
  collect()
  print("values", mode, shown(t))
  for i = 5, 1, -2 do t[name(i)] = "again" end
  print("values", mode, shown(t))
end

-- A table between its rounds: the names that come back do so where they were.
local rounds = {}
for round = 1, 6 do
  for i = 1, 9 do rounds[name(i * round % 11)] = round end
  for i = 1, 9, 2 do rounds[name(i)] = nil end
  collect()
  print("round", round, shown(rounds))
end

-- Objects that something else keeps are where they were, the table that is its own key too.
for _, mode in ipairs(modes) do
  local t, object, call = made(mode), {}, function() end
  t[t] = 1
  t[object] = 2
  t[call] = 3
  t[name(4)] = 4
  t[t], t[object], t[call] = nil, nil, nil
  collect()
  t[call] = 5
  t[object] = 6
  t[t] = 7
  print("objects", mode, shown(t))
end

-- Objects that nothing else keeps are gone, and those that come after them are new to the table.
for _, mode in ipairs(modes) do
  local t, watched, ran = made(mode), setmetatable({}, { __mode = "v" }), 0
  local function fill()
    local proxy = newproxy(true)
    getmetatable(proxy).__gc = function() ran = ran + 1 end
    t[name(0)] = "first"
    local objects = { {}, function() return t end, coroutine.create(function() end), proxy }
    for i = 1, #objects do
      t[objects[i]] = i
      watched[i] = objects[i]
    end
    for i = 1, #objects do t[objects[i]] = nil end
  end
  fill()
  collect()
  local left = 0
  for _ in pairs(watched) do left = left + 1 end
  print("left", mode, left, ran, shown(t))
  local kept = {}
  for i = 1, 3 do
    kept[i] = i == 2 and function() return kept end or {}
    t[kept[i]] = i
  end
  print("new ones", mode, shown(t))
end

-- A loop goes on from a key that it removes while everything dead is collected.
for _, mode in ipairs(modes) do
  local t, steps = made(mode), 0
  local function fill() for i = 1, 20 do t[i % 2 == 0 and name(i) or {}] = i end end
  if mode ~= "none" then t[name(0)] = 0 end
  fill()
  for k in pairs(t) do
    steps = steps + 1
    t[k] = nil
    if mode == "none" or type(k) == "string" then collectgarbage() end
  end
  print("loop", mode, mode == "none" and steps or steps > 0, next(t))
end

-- Userdata whose value died with them, and that a finalizer gives to the table again.
for _, mode in ipairs({ "k", "kv" }) do
  local t, saved = made(mode), nil
  local function fill()
    local proxy = newproxy(true)
    getmetatable(proxy).__gc = function(self) saved = self end
    t[proxy] = mode == "k" and 1 or {}
  end
  fill()
  t[name(1)] = 1
  collectgarbage()
  t[saved] = "again"
  print("given again", mode, shown(t))
end
