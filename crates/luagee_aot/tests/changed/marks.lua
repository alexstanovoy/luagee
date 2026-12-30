-- Facts break one after another while the same calls are under way: what one of them does not go by is nothing to it, and
-- the next may be what it goes by. Every case is a program of its own, after these lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end
noise, hum, din = 1, 1, 1
function reads_noise() return noise + 1 end
function reads_hum() return hum + 1 end
function reads_din() return din + 1 end
print(reads_noise(), reads_hum(), reads_din())

--- in a loop, first what others go by
limit = 10
local function loop(n)
  local sum = 0
  for i = 1, n do
    if i == 2 then run("noise = 'a'") end
    if i == 4 then run("hum = 'b'") end
    if i == 6 then run("limit = '7'") end
    if i == 8 then run("din = 'c'") end
    sum = sum + limit * i
  end
  return sum, limit
end
print(loop(10))
print(loop(3))
print(pcall(reads_noise), pcall(reads_hum), pcall(reads_din))

--- in calls inside each other, a fact of each
alpha, beta, gamma = 1, 2, 3
local function inner(n) local a = gamma + n run("noise = 'a'") a = a + gamma run("alpha = '10'") return a + gamma end
local function middle(n) local b = beta + n b = b + inner(n) + beta run("beta = '20'") return b + beta end
local function outer(n) local c = alpha + n c = c + middle(n) return c + alpha, alpha, beta, gamma end
print(outer(1))
print(outer(2))

--- in the deepest of many calls of one function
base = 1
local function down(n)
  if n == 6 then run("hum = {}") end
  if n == 0 then run("base = '5'") return base * 2 end
  local below = down(n - 1)
  return below + base
end
print(down(3))
print(down(9))

--- after the deepest call, on the way back
base = 1
local function up(n)
  local above = 0
  if n > 0 then above = up(n - 1) end
  if n == 2 then run("noise = 'a'") end
  if n == 4 then run("base = '7'") end
  return above + base
end
print(up(8))
print(up(1))

--- in a function that goes on as its own last call
step = 2
local function count(n, seen)
  if n == 40 then run("noise = nil") end
  if n == 20 then run("step = '4'") end
  if n <= 0 then return seen, step end
  return count(n - step, seen + 1)
end
print(count(60, 0))
print(count(12, 0))

--- in handlers of loaded code that a loop calls
width = 3
local shape = run("local calls = 0 return setmetatable({}, { __index = function(_, key) calls = calls + 1 if calls == 2 then noise = 'a' end if calls == 5 then width = '30' end return calls end, __add = function(a, b) din = 'd' return 100 end })")
local function area(t, n)
  local sum = 0
  for i = 1, n do sum = sum + t.side * width end
  return sum, (t + 1) + width
end
print(area(shape, 8))
print(area(shape, 1))

--- in comparisons and operators of loaded code
scale = 2
local make = run("local calls = 0 local meta = {} meta.__lt = function(a, b) calls = calls + 1 if calls == 1 then hum = 'h' end if calls == 3 then scale = '3' end return calls % 2 == 0 end meta.__concat = function(a, b) noise = {} return 'joined' end return function() return setmetatable({}, meta) end")
local function compare(a, b, n)
  local sum = 0
  for i = 1, n do if a < b then sum = sum + scale else sum = sum + scale * 10 end end
  return sum, (a .. b) .. scale
end
print(compare(make(), make(), 6))

--- while one coroutine waits, and in the ones that go on
unit = 2
local function body(n)
  local sum = 0
  for i = 1, n do
    sum = sum + unit * i
    sum = sum + (coroutine.yield(sum) or 0)
  end
  return sum, unit
end
local first, second, third = coroutine.create(body), coroutine.create(body), coroutine.create(body)
print(coroutine.resume(first, 4))
print(coroutine.resume(second, 3))
run("noise = 'a'")
print(coroutine.resume(first, 1))
run("hum = 'b'")
print(coroutine.resume(first, 1))
run("unit = '9'")
print(coroutine.resume(third, 2))
print(coroutine.resume(second, 5))
run("din = 'c'")
print(coroutine.resume(first, 1))
print(coroutine.resume(second, 5))
print(coroutine.resume(first, 1))
print(coroutine.resume(third, 0))

--- while a coroutine waits in a function that another called
rate = 2
local function wait(x) local got = coroutine.yield(x) return got + rate end
local function twice(x) local a = wait(x) local b = wait(a) return a + b + rate, rate end
local co = coroutine.wrap(function(x) local a, b = twice(x) return a, b, rate end)
print(co(1))
run("noise = 'a'")
print(co(10))
run("rate = '6'")
print(co(20))

--- in a coroutine, while the one that resumed it waits
gain = 2
local function drive(n)
  local co = coroutine.wrap(function() for i = 1, n do if i == 2 then run("noise = 'a'") end if i == 3 then run("gain = '8'") end coroutine.yield(i) end end)
  local sum = 0
  for i = 1, n do sum = sum + co() * gain end
  return sum, gain
end
print(drive(5))
print(drive(1))

--- in protected calls that fail, and after them
bias = 1
local function fails(what) run(what) error("failed", 0) end
local function guarded()
  local sum = bias
  local ok, e = pcall(fails, "noise = 'a'")
  sum = sum + bias
  ok, e = pcall(fails, "bias = '4'")
  sum = sum + bias
  ok, e = pcall(fails, "hum = 'b'")
  return sum + bias, bias, ok, e
end
print(guarded())
print(guarded())
