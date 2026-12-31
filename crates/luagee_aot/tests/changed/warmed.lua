-- Something changes after compiled functions were called through their values many times, by who knows nothing of them:
-- what was found at the first of these calls must not outlast it. Every case is a program of its own, after these lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end
local any = run("return function(...) return ... end")
local again = run("return function(f, ...) f(...) f(...) return f(...) end")
function first(f, a, b, c) local r f(a, b, c) for i = 1, 3 do r = f(a, b, c) end return r end
function pair(f, ...) local r, s f(...) for i = 1, 3 do r, s = f(...) end return r, s end
local function own(x) return x end
print(first(own, 1), first(any(own), 2), pair(own, 3), pair(any(own), 4), again(own, 5))

--- the globals of a function are replaced, and come back
word = "global"
function tell(x) return word, x end
for i = 1, 2 do print(tell(any(i))) end
local function all() print(first(any(tell), 1), again(tell, 2)) print(pair(any(tell), 3)) end
all()
local other = { word = "other" }
run("setfenv(tell, ...)", other)
all()
other.word = 5
all()
run("setfenv(tell, _G)")
all()
word = "changed"
all()
run("word = {}")
print(type(first(any(tell), 1)), type(pair(any(tell), 2)))

--- the globals of one of several closures of a function are replaced
count = 10
local function counter(by) return function(x) count = count + by return count, x end end
local one, two = counter(1), counter(2)
for i = 1, 2 do one(any(1)) two(any(2)) end
print(first(any(one), 1), first(any(two), 1), again(one, 1), again(two, 1), count)
run("setfenv(..., { count = 1000 })", one)
print(first(any(one), 1), first(any(two), 1), again(one, 1), again(two, 1), count)
local three = counter(3)
print(first(any(three), 1), again(three, 1), count)

--- a function replaces its own globals while it is called
word = "global"
function switch(to) if to then setfenv(1, to) end return word end
for i = 1, 2 do switch() end
print(first(any(switch)), again(switch))
print(pcall(first, any(switch), { word = "own" }))
print(first(any(switch)), again(switch), word)

--- a global that a function reads gets a value of another type
limit = 10
function below(x) return x < limit, limit end
for i = 1, 2 do print(below(any(i))) end
print(first(any(below), 1), pair(any(below), 2)) print(again(below, 3))
run("limit = '10'")
print(pcall(first, any(below), 1)) print(pcall(pair, any(below), 2)) print(pcall(again, below, 3))
run("limit = 2")
print(first(any(below), 1), pair(any(below), 2)) print(again(below, 3))

--- a field, a method, a metatable and a shared variable change one after the other
local shared = 1
local point = setmetatable({ x = 1 }, { __index = { size = function(self) return self.x + shared end } })
function size(p) return point:size(), point.x, shared, p end
function share(x) shared = x return shared end
for i = 1, 2 do print(size(any(i))) share(i) end
local function all() print(pcall(first, any(size), 1)) print(pcall(pair, any(size), 2)) print(pcall(again, size, 3)) end
all()
run("local point = ... point.x = '7'", point)
all()
run("getmetatable(...).__index.size = function() return 'sized' end", point)
all()
run("share('text')")
all()
run("setmetatable(..., nil)", point)
all()

--- what others go by changes, and then what the function goes by
noise, hum, base = 1, 1, 1
function reads_noise() return noise + 1 end
function reads_hum() return hum + 1 end
function add(x) return x + base end
for i = 1, 2 do reads_noise() reads_hum() print(add(any(i))) end
print(first(any(add), 1), again(add, 2))
run("noise = 'a'")
print(first(any(add), 1), again(add, 2))
run("hum = 'b'")
print(first(any(add), 1), again(add, 2))
run("base = '5'")
print(first(any(add), 1), again(add, 2))

--- arguments of every type take turns with those the compiler knows
function scaled(n, by) return n * by, by end
function named(t, key) return t.name .. key end
for i = 1, 3 do print(scaled(i, 2), named({ name = "n" }, "k")) end
local odd = { 1, "2", 2.5, -0.0, 0 / 0, 1 / 0, 2 ^ 60, true, false, any(nil), { name = 5 }, print, any(own), coroutine.create(own) }
for i = 1, 14 do
  local x = odd[i]
  for _, y in ipairs({ 2, "3", 0.5 }) do
    local ok, r = pcall(first, any(scaled), x, y)
    local ok2, r2, s2 = pcall(pair, any(scaled), x, y)
    print(i, y, ok, ok and r, ok2, ok2 and r2, ok2 and s2, pcall(again, scaled, 3, 2))
  end
  print(i, pcall(first, any(named), x, "k"), first(any(named), { name = "own" }, "k"))
end
print(pcall(first, any(scaled)), pcall(first, any(scaled), 1), first(any(scaled), 1, 2, 3))
print(pcall(pair, any(scaled)), pcall(pair, any(scaled), 1), pair(any(scaled), 1, 2, 3, 4, 5))

--- any number of arguments, of every type
function counted(...) return select("#", ...), ... end
function rest(a, ...) return a, select("#", ...) end
for i = 1, 2 do print(counted(any(i)), counted(any(1, "b", {}) == 1), rest(i, i), rest(i, i, i)) end
print(first(any(counted)), first(any(counted), 1), first(any(counted), nil, nil), first(any(counted), "a", {}, print))
for _, f in ipairs({ counted, rest }) do
  print(pair(any(f))) print(pair(any(f), 1)) print(pair(any(f), "a", nil)) print(pair(any(f), 1, 2, 3, 4)) print(pair(any(f), 1, "x", {}, nil))
  print((select("#", again(f, 1, nil, nil))))
end

--- a function among the arguments gets other globals
word = "global"
function said() return word end
function calls(f) return f() .. "!" end
for i = 1, 2 do print(calls(said)) end
print(first(any(calls), said), again(calls, said))
run("setfenv(said, { word = 'other' })")
print(first(any(calls), said), again(calls, said))
print(first(any(calls), run("return function() return 'loaded' end")), pcall(first, any(calls), 5))

--- a function that calls itself through its value breaks what it goes by
depth = 1
function nest(n, f)
  if n == 0 then run("depth = '3'") return depth end
  local below = f(n - 1, f)
  return below + depth
end
for i = 1, 2 do nest(any(1), any(own)) end
run("depth = 1")
print(first(any(own), 1))
print(pcall(nest, 5, any(nest)))
print(first(any(nest), 4, any(nest)))

--- a function is called by a handler, by the library and through __call
unit = 2
function grow(a, b) return (tonumber(b) or 1) * unit end
for i = 1, 2 do print(grow(any(i), any(i))) end
local t = setmetatable({}, { __index = any(grow), __add = any(grow), __call = any(grow), __concat = any(grow) })
local function all()
  local list = { 3, 1, 2 }
  table.sort(list, function(a, b) return grow(0, a) < grow(0, b) end)
  print(t[4], t + 5, t(6), t .. 7, table.concat(list, " "), (("a1b2"):gsub("(%a)(%d)", any(grow))), select(2, pcall(any(grow), 0, 8)))
end
all() all()
run("unit = 2.5")
all() all()
run("unit = '3'")
all() all()

--- loaded code asks for a traceback of functions called before
function inner(f) return f() end
function outer(f) local r = inner(f) return r end
for i = 1, 2 do print(outer(any(own))) end
print(first(any(outer), own), again(outer, own))
print(run("local f, own = ... return xpcall(function() local r = f(function() error('deep') end) return r end, function(e) return (e .. debug.traceback('', 2)):gsub('\\n%s*', ';') end)", outer, own))
print(first(any(outer), own), again(outer, own))
print(pcall(outer, run("return function() return (debug.traceback('at', 1):gsub('\\n%s*', ';')) end")))

--- loaded code asks for a traceback of calls that nobody else asks for
function check(n) if n > 2 then error("too much") end return n end
function checks(x) local r = check(tonumber(x) or 0) return r end
for i = 1, 2 do print(checks(any(i))) end
local traced = "local f = ... return xpcall(function() local r = f(3) return r end, function(e) return ((e .. debug.traceback('', 2)):gsub('\\n%s*', ';')) end)"
print(first(any(checks), 1), again(checks, 2))
print(run(traced, checks))
print(first(any(checks), 1), again(checks, 2), pcall(first, any(checks), 4))
print(run(traced, checks))

--- only loaded code runs a function in a coroutine
function relay(f, x) local r = f(x) return r + 1 end
for i = 1, 2 do print(relay(any(own), i)) end
print(first(any(relay), own, 1), again(relay, own, 2))
print(run("local relay = ... local co = coroutine.wrap(function() return relay(coroutine.yield, 5) + relay(coroutine.yield, 6) end) return co(), co(10), co(20)", relay))
print(first(any(relay), own, 1), again(relay, own, 2))

--- a function that may wait is called where it can and where it cannot
gain = 1
function wait(x) local got = coroutine.yield(x) return (got or 0) + gain end
function waits(f, x) local r = f(x) local s = f(r) return r + s end
local function drive(f, ...)
  local co = coroutine.wrap(f)
  local a = co(...) local b = co(10) local c = co(20)
  return a, b, c
end
for i = 1, 2 do print(drive(function() return waits(wait, i) end)) end
print(drive(waits, any(wait), 5)) print(drive(waits, any(wait), 6))
print(pcall(first, any(wait), 1)) print(pcall(again, wait, 1))
print(drive(waits, any(wait), 7))
print(drive(run("return function(f, x) local r = f(x) return r + f(r) end"), wait, 8))
run("gain = '100'")
print(drive(waits, any(wait), 9)) print(pcall(first, any(wait), 1))

--- a function that runs once is called again and again
made = 0
local function setup(x) made = made + 1 local state = { x } return function(y) state[#state + 1] = y return #state, made end end
local add = setup(any(1))
print(add(any(1)), add(any(2)))
print(first(any(add), 3), again(add, 4))
local other = first(any(setup), 5)
print(other(1), other(2), first(any(other), 3), again(other, 4), made)
print(add(5), first(any(add), 6), made)

--- a function that runs once is called by a function that was left, and then again
tuned, made = 1, 0
local function setup(x) made = made + 1 local state = { x } return function(y) state[#state + 1] = y return #state, made end end
print(tuned + 1)
run("tuned = '5'")
print(tuned + 1)
local add = setup(any(1))
print(add(any(1)), add(any(2)))
local other = first(any(setup), 5)
print(other(1), add(3), other(2), add(4), again(setup, 6)(7), made)

--- closures come and go in each other's places
local kept = {}
local function make(i) return function(x) return x + i end end
local function text(i) return function(x) return x .. i end end
for round = 1, 20 do
  local f = round % 2 == 0 and make(round) or text(round)
  kept[round % 3] = f
  local r = first(any(f), round)
  if round % 5 == 0 then collectgarbage() end
  if round % 7 == 0 then run("collectgarbage()") end
  print(round, r, again(f, 1), pair(any(kept[round % 3]), 2))
end

--- tables become weak and userdata get finalizers
local cache = {}
function keep(k, v) cache[k] = v return cache[k] end
function held(k) local t = { k } cache[1] = t return cache[1][1] end
for i = 1, 2 do keep(any(i), any(i)) print(held(any(i))) end
print(first(any(keep), "a", "b"), again(keep, "c", "d"), first(any(held), 1), again(held, 2))
run("setmetatable(..., { __mode = 'v' })", cache)
print(first(any(keep), "a", "b"), again(keep, "c", "d"), first(any(held), 1), again(held, 2))
run("getmetatable(newproxy(true)).__gc = function() end")
collectgarbage()
print(first(any(keep), "a", "b"), again(keep, "c", "d"), first(any(held), 1), again(held, 2))

--- a function breaks what it goes by, over and over
state = 1
function advance(x) local before = state run("state = ...", x) return before, state end
for i = 1, 2 do advance(any(i)) end
for _, x in ipairs({ 5, "text", 2.5, 7 }) do print(pair(any(advance), x)) print(again(advance, x)) print(first(any(advance), x)) end
