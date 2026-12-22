-- A weak table forgets what nothing else holds, whichever way that got there and is asked for; the rest it keeps.
local function kind(x) return type(x) == "table" and "table" or type(x) == "function" and "function" or tostring(x) end
local function show(name, ...)
  local shown = {}
  for i = 1, select("#", ...) do shown[i] = kind((select(i, ...))) end
  print(name, table.concat(shown, " "))
end

local cache = setmetatable({}, { __mode = "v" })
local object = {}
cache.field = object
object = nil
collectgarbage()
show("field", cache.field, rawget(cache, "field"), next(cache))
local item = { 1 }
cache[1] = item
item = nil
collectgarbage()
show("item", cache[1], #cache)
local function made() return {} end
cache.made = made()
collectgarbage()
show("made", cache.made)
do local inner = {} cache.inner = inner end
collectgarbage()
show("inner", cache.inner)
local call = function() return cache end
cache.call = call
show("function", cache.call() == cache)
call = nil
collectgarbage()
show("function", cache.call, pcall(function() return cache.call() end))
local kept = {}
cache.kept, cache.text, cache.number, cache.yes = kept, "a text that is long enough not to be a short one, and longer", 5, true
collectgarbage()
show("kept", cache.kept == kept, cache.text, cache.number, cache.yes)
local from_constructor = setmetatable({ field = {}, { "item" }, kept = kept, 7 }, { __mode = "v" })
collectgarbage()
show("constructor", from_constructor.field, from_constructor[1], from_constructor.kept == kept, from_constructor[2])

local by_key = setmetatable({}, { __mode = "k" })
local key = {}
by_key[key], by_key.name, by_key[1] = "value", {}, {}
show("keys", by_key[key], by_key.name, by_key[1])
key = nil
collectgarbage()
local left = 0
for k in pairs(by_key) do left = left + 1 end
show("keys", left, by_key.name, by_key[1])

-- What is gone is looked for where `__index` leads.
local behind = setmetatable({}, { __mode = "v", __index = { field = "behind" } })
behind.field = {}
show("behind", behind.field)
collectgarbage()
show("behind", behind.field)

-- The mode may come later, or under a name made when the program runs.
local late = { field = {} }
collectgarbage()
show("late", late.field)
local mode = {}
setmetatable(late, mode)
collectgarbage()
show("late", late.field)
mode["__" .. "mode"] = "v"
collectgarbage()
show("late", late.field)

-- Loops that wait until something is collected.
local function wait(rounds, holds)
  local n = 0
  while holds() do
    n = n + 1
    local garbage = {}
    for i = 1, 100 do garbage[i] = { i } end
    if n == rounds then return "still there" end
  end
  return "gone"
end
cache.waited = {}
show("wait", wait(100000, function() return cache.waited end))
cache[1] = {}
show("wait", wait(100000, function() return cache[1] end))
cache.waited = kept
show("wait", wait(10, function() return cache.waited end))
local function inline(t)
  t.field, t[1] = {}, {}
  while t.field do local garbage = { {}, {}, {} } end
  repeat local garbage = { {}, {}, {} } until not t[1]
  return t.field, t[1]
end
show("inline", inline(cache))
show("inline", inline(setmetatable({}, { __mode = "kv" })))
for i = 1, 3 do
  local t = setmetatable({}, { __mode = "v" })
  t.a, t.b = {}, kept
  collectgarbage()
  show("loop", t.a, t.b == kept)
end

-- When a variable stops holding an object: set to something else, out of scope, or its function over.
local weak = setmetatable({}, { __mode = "v" })
local function gone(name) collectgarbage() print(name, weak[name] == nil) end
local a = {} weak.a = a a = nil gone("a")
local b = {} weak.b = b local function use_b() return b end b = nil gone("b") print(use_b())
local c = {} weak.c = c c = { 1 } gone("c") print(#c)
do local d = {} weak.d = d end gone("d")
for i = 1, 2 do local f = {} weak.f = f if i == 2 then break end end gone("f")
for _, g in ipairs({ {}, {} }) do weak.g = g end gone("g")
local h, i = {}, {} weak.h, weak.i = h, i h, i = i, nil gone("h") print(weak.i == h)
local j = {} weak.j = j j = false gone("j")
if a == nil then local k = {} weak.k = k end gone("k")
local l = { {} } weak.l = l[1] l[1] = nil gone("l")
local m = { x = {} } weak.m = m.x m.x = nil gone("m")
local n = function() end weak.n = n n = nil gone("n")
local o = coroutine.create(function() end) weak.o = o o = nil gone("o")
local p = coroutine.wrap(function() local inner = {} weak.p = inner coroutine.yield() end) p() print(weak.p ~= nil) p() gone("p")
glob = {} weak.q = glob glob = nil gone("q")
local r = {} weak.r = r local s = r r = nil collectgarbage() print("r", weak.r == s) s = nil gone("r")
local t = setmetatable({}, { __index = function() local new = {} weak.t = new return new end }) local _ = t.x _ = nil gone("t")
repeat local v = {} weak.v = v until true gone("v")
local w = {} weak.w = w goto skip do w = 5 end ::skip:: w = nil gone("w")
local x = { {} } for _, y in pairs(x) do weak.x = y end x = nil gone("x")
local function f(z) weak.z = z z = nil gone("z") local y = {} weak.y = y return function() return y end end
local keep = f({}) print(weak.y == keep()) keep = nil gone("y")
local function recurse(depth) local mine = {} weak[depth] = mine if depth > 0 then recurse(depth - 1) end return depth end
recurse(5) collectgarbage() for depth = 0, 5 do print(depth, weak[depth]) end
local ended = {}
local function make(name) local new = newproxy(true) getmetatable(new).__gc = function() ended[#ended + 1] = name end return new end
local p1, p2 = make("p1"), make("p2") p1 = nil collectgarbage() print(table.concat(ended, " ")) p2 = nil collectgarbage() print(table.concat(ended, " "))
do local p3 = make("p3") end collectgarbage() print(table.concat(ended, " "))
local held = { make("p4"), p = make("p5") } held[1] = nil collectgarbage() print(table.concat(ended, " ")) held.p = nil collectgarbage() print(table.concat(ended, " "))
local p6 = make("p6") print(type(p6))
