-- Extra arguments: counted, selected, passed on, put into tables, and nested in calls.
local function g(...)
  local n = tostring(...)
  print(type((...)), n, select('#', ...))
  print(...)
  return ...
end
print(g(5, nil, 7))
local function h(...)
  local a, b = {}, {}
  a.x, b.x = 1, 2
  local n = select('#', g(...))
  return a.x, b.x, n, ...
end
print(h(1, 2, 3, 4))
local function count(...) return select('#', ...) end
local function pass(...) local t = {...}; local c = count(...); return c, #t, ... end
print(pass(1, nil, 3))
print(pass())
local function sum(...)
  local s = 0
  for i = 1, select('#', ...) do s = s + (select(i, ...)) end
  return s
end
print(sum(1, 2, 3, 4.5))
print(select(2, "a", "b", "c"))
print(select(-1, "a", "b", "c"))
print(pcall(select, 0, "a"))
print(pcall(function(...) return select(-5, ...) end, 1, 2))
print(select(5, 1, 2))
local function mid(...) return (select(2, ...)) end
print(mid(1), mid(1, 2), mid(1, 2, 3))
local function nest(...)
  local function inner(...) return select('#', ...), ... end
  return inner(..., ...)
end
print(nest(1, 2, 3))
print((nest(1, 2, 3)))
print(string.format("%s %s", select(2, 1, 2, 3)))
print(math.max(select(1, 4, 9, 2)))
local function deep(n, ...) if n == 0 then return ... end return deep(n - 1, n, ...) end
print(deep(5, "end"))
print(unpack({1, 2, 3}, 2))
print(unpack({1, 2, nil, 4}, 1, 4))
local t = {count(unpack({1, 2, 3})), unpack({4, 5})}
print(#t, t[1], t[2], t[3])
