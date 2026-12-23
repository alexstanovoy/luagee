-- A local function that calls itself, whose name something else is given later: it then calls that.
local function make(k)
  local function count(n) if n == 0 then return k end return count(n - 1) end
  local first, same = count(3), count
  count = function(n) return -n end
  return first, same(0), same(2), count(5)
end
print(make(1))
print(make("two"))
for i = 1, 3 do
  local function step(n) if n > 4 then return i * n end return step(n + 1) end
  local kept = step
  if i == 2 then step = tostring end
  print(kept(1), step(9), kept == step)
end
local function twice(n)
  local function inner(m) return function() if m == 0 then return n end return inner(m - 1)() end end
  local before = inner(2)
  local value = before()
  inner = function(m) return function() return "other", m end end
  return value, before()
end
print(twice(7))
