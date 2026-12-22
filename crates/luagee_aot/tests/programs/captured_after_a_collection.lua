-- What only a closure made later uses is still in use: by what is called and by the loops before the closure is made.
local function show(...)
  local shown = {}
  for i = 1, select("#", ...) do shown[i] = tostring((select(i, ...))) end
  print(table.concat(shown, " "))
end
local function returned(a)
  local t = { a }
  show("between")
  return function() return t[1] end
end
show(returned(1)(), returned("x")())
local function written(a)
  local t, n
  if a then t, n = { a }, 5 end
  show("between")
  return function(x) t, n = t or { x }, (n or 0) + 1 return t[1], n end
end
local w1, w2 = written(1), written()
show(w1(2)) show(w1(3)) show(w2(4)) show(w2(5))
local function around(a, ...)
  local t, s, rest = { a }, "a string of its own, long enough: " .. tostring(a), { ... }
  for i = 1, 3 do local garbage = { i, { i } } end
  local i = 0
  while i < 3 do i = i + 1 local garbage = { i } end
  for _, v in ipairs(rest) do local garbage = { v } end
  return function() return function() return t[1], s, #rest end end
end
show(around(1, 2, 3)()()) show(around("x")()())
local function handed(a)
  local t = { a }
  show("called", pcall(function() end))
  show("called", pcall(function() show(t[1]) end))
  local u = { a }
  show("called", pcall(function() show(u[1]) return u[1] end))
  local thread = coroutine.wrap(function(x) local v = { x } coroutine.yield() show(t[1], u[1], v[1]) return function() return v[1] end end)
  thread(a) show("between")
  local f = thread() show("between")
  return f()
end
show(handed(1)) show(handed("x"))
local function many(a, b, c, d, e)
  a, b, c, d, e = { a }, { b }, { c }, { d }, { e }
  show("between")
  local fs = {}
  for i = 1, 2 do
    local own = { i }
    show("between")
    fs[i] = function() return a[1], b[1], c[1], d[1], e[1], own[1] end
  end
  show("between")
  return fs
end
for i, f in ipairs(many(1, 2, 3, 4, 5)) do show(f()) end
local function recursive(n)
  local kept = { n }
  if n == 0 then return function() return kept[1] end end
  local inner = recursive(n - 1)
  return function() return kept[1] + inner() end
end
show(recursive(5)())
