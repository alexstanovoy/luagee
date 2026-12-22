-- Arrays that begin at any place and have gaps: some are only read under the keys they have, others show their length or
-- the order of their keys, which must be the same however they are stored.

local function sieve(n)
  local prime, count = {}, 0
  for i = 2, n do prime[i] = true end
  for i = 2, n do
    if prime[i] then
      count = count + 1
      for j = i * i, n, i do prime[j] = false end
    end
  end
  return count, prime[1], prime[n + 1], prime[0]
end
print("sieve", sieve(1000))

-- Filled from `from` with a step, and read back under every key around.
local function unseen(from, step)
  local t, sum = {}, 0
  for i = from, from + 40 * step, step do t[i] = i end
  for i = from - 20, from + 41 * step do sum = sum * 3 % 1000003 + (t[i] or 1) end
  t[from + step] = nil
  t[from - 1] = -1
  for i = from - 20, from + 41 * step do sum = sum * 3 % 1000003 + (t[i] or 1) end
  return sum
end
local function measured(from, step)
  local t = {}
  for i = from, from + 40 * step, step do t[i] = i end
  local before = #t
  t[from - 1] = -1
  return before, #t
end
local function listed(from, step)
  local t, keys = {}, {}
  for i = from, from + 40 * step, step do t[i] = i end
  t[from - 1] = -1
  t.name = true
  t[from - 2] = -2
  for k in pairs(t) do keys[#keys + 1] = tostring(k) end
  return table.concat(keys, " ")
end
for _, from in ipairs { -3, 0, 1, 2, 3, 4, 5, 15, 16, 17, 18, 100 } do
  for step = 1, 5 do
    print(from, step, unseen(from, step), measured(from, step))
    if step < 3 then print(listed(from, step)) end
  end
end

-- A number that is there already must not be hidden by a gap that is filled over it.
local function met(first)
  local t, seen = {}, {}
  t[first] = "first"
  for i = 2, 12 do
    if i ~= first then t[i] = i end
  end
  for i = 0, 13 do seen[#seen + 1] = tostring(t[i]) end
  return table.concat(seen, " ")
end
print(met(1)) print(met(4)) print(met(7)) print(met(12)) print(met(100))

-- Items that are given together meet numbers that are there already.
local function given(...) return { [2] = "two", [4] = "four", name = "given", ... } end
for n = 0, 6 do
  local seen = {}
  for k, v in pairs(given(unpack({ 1, 2, 3, 4, 5, 6 }, 1, n))) do seen[#seen + 1] = tostring(k) .. "=" .. tostring(v) end
  print(n, table.concat(seen, " "))
end

-- Next to other keys, and to 0, what follows is still found.
local mixed = { [0] = "zero", name = "mixed" }
for i = 1, 20 do mixed[i] = i end
mixed[25] = 25
for i = 24, 21, -1 do mixed[i] = i end
print(#mixed, mixed[0], mixed.name, mixed[21], mixed[25], mixed[26])
local order = {}
for k in pairs(mixed) do order[#order + 1] = tostring(k) end
print(table.concat(order, " "))

-- A window that slides up, and one that slides down.
local window, sum = {}, 0
for i = 2, 200 do
  window[i] = i
  sum = sum + (window[i - 10] or 0)
  window[i - 10] = nil
end
for i = 180, 210 do sum = sum * 2 % 1000003 + (window[i] or 1) end
for i = 200, -20, -1 do
  window[i] = i
  sum = sum * 2 % 1000003 + (window[i + 10] or 0)
  window[i + 10] = nil
end
print(sum)

-- What is looked at somewhere else is looked at: through another name, a field, a function, a library's function.
local function through(look)
  local t = {}
  for i = 3, 9 do t[i] = i end
  t[1] = 1
  return look(t)
end
print(through(function(t) return #t end))
print(through(function(t) local box = { t } return #box[1] end))
print(through(function(t) return pcall(table.concat, t, ",") end))
print(through(function(t) return unpack(t) end))
print(through(function(t) return next(t) end))
print(through(function(t) table.insert(t, 7) return t[2], t[3] end))
print(through(function(t) return table.remove(t), t[1] end))
print(through(function(t) return select("#", pcall(next, t)) end))
print(through(function(t) return table.maxn(t) end))
print(through(function(t) local n = 0 for i in ipairs(t) do n = n + i end return n end))
print(through(function(t) return coroutine.wrap(function(u) return #u end)(t) end))

-- One that is only put into another table is still listed when that is written out.
local buffer = require("string.buffer")
local inner = { name = "inner" }
for i = 2, 6 do inner[i] = i end
local written = buffer.encode({ inner, deeper = { inner } })
local shown = {}
for k, v in pairs(buffer.decode(written)[1]) do shown[#shown + 1] = tostring(k) .. "=" .. tostring(v) end
print(#written, table.concat(shown, " "))

-- Holes of such an array have a metatable's say.
local negated = setmetatable({}, { __index = function(_, k) return -k end })
for i = 3, 9, 2 do negated[i] = i end
print(negated[1], negated[2], negated[3], negated[4], negated[9], negated[10])
local kept = {}
local watched = setmetatable({}, { __newindex = function(t, k, v) kept[#kept + 1] = k rawset(t, k, v) end })
for i = 3, 9, 2 do watched[i] = i end
watched[4], watched[5] = 4, 5
print(table.concat(kept, " "), watched[4], watched[5], watched[6])
