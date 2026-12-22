-- `t[k] = f(t[k])`: the write goes to where the read found the key, if that is still its place.

local names = { "a", "of", "words", "a longer name", "a name that is longer than thirty-eight bytes", 7, 2.5, true, print }
local counts = {}
for round = 1, 50 do
  for i = 1, #names do
    local name = names[i]
    counts[name] = (counts[name] or 0) + i
  end
end
local all = {}
for i = 1, #names do all[i] = counts[names[i]] end
print(table.concat(all, " "))

-- Equal texts that were made in different ways are one key.
local made = {}
for i = 1, 30 do
  local short, long = "k" .. i % 3, ("long "):rep(9) .. i % 3
  made[short] = (made[short] or 0) + 1
  made[long] = (made[long] or 0) + 1
end
print(made.k0, made.k1, made.k2, made[("long "):rep(9) .. 1])

-- In between the table gets other keys, loses them, or loses this one; what comes new after that moves the others.
local crowds = 0
local function crowd(t, n)
  crowds = crowds + 1
  for i = 1, n do t[crowds .. "key" .. i] = i end
  return 0
end
local function clear(t) for k in pairs(t) do t[k] = nil end return 0 end
local function size(t) local n = 0 for _ in pairs(t) do n = n + 1 end return n end
for _, key in ipairs { "own", false, crowd } do
  local t = { first = 1 }
  t[key] = 5
  t[key] = t[key] + crowd(t, 3)
  print(t[key], size(t))
  t[key] = t[key] + crowd(t, 40)
  print(t[key], size(t))
  t[key] = t[key] + clear(t)
  print(t[key], size(t))
  t[key] = t[key] + clear(t) + crowd(t, 40)
  print(t[key], size(t))
  t[key] = t[key] and nil
  print(t[key], size(t))
  t[key] = (t[key] or 1) + clear(t) + crowd(t, 9)
  print(t[key], size(t))
  for i = 1, 30 do t[key] = t[key] + clear(t) + crowd(t, i % 7) end
  local all = 0
  for k, v in pairs(t) do if k ~= key then all = all + v end end
  print(t[key], size(t), all)
end

-- The key itself changes, or there is none.
local t, k = { a = 1, b = 10 }, "a"
local function other() k = "b" return 100 end
t[k] = other() + t[k]
print(t.a, t.b)
k = "a"
t[k] = t[k] + other()
print(t.a, t.b, k)
local none
print(pcall(function() t[none] = (t[none] or 0) + 1 end))
print(pcall(function() t[none] = t[none] end))
local function lost() none = nil return 1 end
none = "a"
print(pcall(function() t[none] = t[none] + lost() end), t.a)
print(pcall(function() local key = none t[key] = lost() + (t[key] or 0) end))

-- The read may not be made, or be one of several.
local choice = { yes = 1 }
for i, key in ipairs { "yes", "no", "yes", "other", "no" } do
  choice[key] = i % 2 == 0 and choice[key] or i
  choice[key] = choice[key] and choice[key] + (choice[key] or 0)
end
print(choice.yes, choice.no, choice.other)

-- The keys of a metatable matter to other tables, each time they are written.
local meta = {}
local object = setmetatable({}, meta)
for round = 1, 3 do
  print(object.x, pcall(function() return object + 1 end))
  for event in ("__index __add __index"):gmatch("%S+") do
    meta[event] = meta[event] or function(_, x) return type(x) .. round end
  end
  print(object.x, object + 1)
  for event in ("__index __add"):gmatch("%S+") do meta[event] = meta[event] and nil end
end
print(object.x, pcall(function() return object + 1 end))

-- Both have handlers.
local log = {}
local watched = setmetatable({}, {
  __index = function(_, key) log[#log + 1] = "read " .. tostring(key) return 0 end,
  __newindex = function(self, key, value) log[#log + 1] = "write " .. tostring(key) rawset(self, key, value) end,
})
for _, key in ipairs { "x", "y", "x", "y", "x" } do watched[key] = watched[key] + 1 end
print(watched.x, watched.y, table.concat(log, ", "))

-- An object is forgotten in between.
local weak = setmetatable({}, { __mode = "k" })
do
  local thing = {}
  weak[thing] = 1
  weak[thing] = weak[thing] + (collectgarbage() or 0)
  print(weak[thing])
end

-- Fields of fields, and what several names stand for.
local tree = { count = { left = 1 } }
local side, same = "left", tree.count
for i = 1, 3 do
  tree.count[side] = tree.count[side] + 1
  same[side] = tree.count[side] * 2
  if i == 2 then tree.count = { left = 100 } end
end
print(tree.count.left, same.left)
