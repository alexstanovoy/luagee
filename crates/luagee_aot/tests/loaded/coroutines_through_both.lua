-- Coroutines that suspend in one side's functions while the other's are under way.
local function load_source(text) return assert(loadstring(text .. " --" .. tostring(1))) end

local doubles = coroutine.wrap(load_source("local n = ... while true do n = coroutine.yield(n * 2) end"))
print(doubles(1), doubles(2), doubles(3))
local co = coroutine.create(function(x)
  local y = load_source("return coroutine.yield(...)")(x)
  print("inside", y)
  return "done"
end)
print(coroutine.resume(co, "first"))
print(coroutine.resume(co, "second"))
print(coroutine.status(co), coroutine.resume(co))

function pause(x) local got = coroutine.yield(x) return got end
local each = load_source([[
  return coroutine.wrap(function(...)
    for i = 1, select("#", ...) do pause((select(i, ...))) end
    return "end"
  end)
]])()
print(each("a", "b"), each(), each())
print(pcall(each))

-- Out of metamethods, iterators, protected calls, and callbacks.
local kinds = coroutine.wrap(function()
  local t = load_source([[
    local function ask(kind) return function() return coroutine.yield(kind) end end
    return setmetatable({}, {
      __index = function(_, k) return coroutine.yield(k) end, __newindex = ask("newindex"), __add = ask("add"), __lt = ask("lt"),
      __concat = ask("concat"), __eq = ask("eq"), __call = function(_, x) return coroutine.yield("call" .. x) end,
    })
  ]])()
  local same = load_source("return setmetatable({}, getmetatable(...))")(t)
  print(t.key, t + 1, t < same, t .. "x", t(5), t == same)
  t.field = 1
  for i in load_source("return function(_, i) i = coroutine.yield('round') if i < 3 then return i end end, nil, 0")() do print("i", i) end
  print(pcall(load_source("return coroutine.yield('protected')")))
  print(pcall(load_source("coroutine.yield('fails') error('after')")))
  return "over"
end)
local asked, round = kinds(), 0
while asked ~= "over" do
  round = round + 1
  print("->", asked)
  asked = kinds(round % 4)
end
print(pcall(table.sort, { 3, 2, 1 }, load_source("return coroutine.yield()")))
print(pcall(load_source("coroutine.yield()")))

-- One that is never finished, and one that fails.
local waiting = coroutine.wrap(load_source("local t = { 'kept' } coroutine.yield(t) return t[1]"))
local held = waiting()
held[1] = "changed"
collectgarbage()
print(waiting())
local failing = coroutine.create(load_source("local t = nil return t.x"))
print(coroutine.resume(failing))
print(debug.traceback(failing))
print(coroutine.isyieldable(), coroutine.wrap(load_source("return coroutine.isyieldable(), coroutine.running() ~= nil"))())
