-- Loaded code changes metatables that compiled code relies on. Every case is a program of its own, after these lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end

--- a table without a metatable gets one
local t = { 1, 2 }
local function read(i) return t[i] end
print(read(1), read(9))
run("setmetatable(..., { __index = function(_, k) return 'none at ' .. k end })", t)
print(read(1), read(9))
run("setmetatable(..., nil)", t)
print(read(9))

--- a method is replaced in the class
local Account = {} Account.__index = Account
function Account.new(b) return setmetatable({ balance = b }, Account) end
function Account:deposit(v) self.balance = self.balance + v return self.balance end
local account = Account.new(10)
local function pay(n) local last for i = 1, n do last = account:deposit(i) end return last end
print(pay(3))
run("local A = ... local old = A.deposit A.deposit = function(self, v) return old(self, v * 100) end", Account)
print(pay(3))
run("(...).deposit = nil", Account)
print(pcall(pay, 1))

--- an object gets a method of its own
local Class = {} Class.__index = Class
function Class:name() return "class" end
local one, two = setmetatable({}, Class), setmetatable({}, Class)
local function names() return one:name() .. " " .. two:name() end
print(names())
run("(...).name = function() return 'own' end", two)
print(names())

--- an object gets another class
local Cat, Dog = {}, {} Cat.__index, Dog.__index = Cat, Dog
function Cat:speak() return "meow" end
function Dog:speak() return "woof" end
local pet = setmetatable({}, Cat)
local function speak() return pet:speak() end
print(speak(), Dog.speak())
run("setmetatable(...)", pet, Dog)
print(speak())
run("setmetatable(..., { __index = { speak = function() return 'moo' end } })", pet)
print(speak())
run("setmetatable(..., nil)", pet)
print(pcall(speak))

--- the class a class inherits from is changed
local Base = {} Base.__index = Base
function Base:who() return "base" end
local Derived = setmetatable({}, { __index = Base }) Derived.__index = Derived
local object = setmetatable({}, Derived)
local function who() return object:who() end
print(who())
run("getmetatable(...).__index = { who = function() return 'other base' end }", Derived)
print(who())
run("(...).who = function() return 'derived' end", Derived)
print(who())

--- operators appear and change
local Vector = {} Vector.__index = Vector
local function vector(x) return setmetatable({ x = x }, Vector) end
Vector.__add = function(a, b) return vector(a.x + b.x) end
local a, b = vector(1), vector(2)
local function add() return (a + b).x end
local function less() return a < b end
print(add(), pcall(less))
run("local V = ... V.__add = function() return { x = 'added' } end V.__lt = function() return true end", Vector)
print(add(), pcall(less))
run("(...).__add = nil", Vector)
print(pcall(add))

--- equality and order and length and concat are given handlers
local mt = {}
local a, b = setmetatable({}, mt), setmetatable({}, mt)
local function all() return a == b, a ~= b, #a, pcall(function() return a <= b end) end
print(all())
run([[local mt = ...
  mt.__eq = function() return true end
  mt.__le = function() return true end
  mt.__len = function() return 42 end
  mt.__concat = function() return 'joined' end
  mt.__unm = function() return 'negated' end]], mt)
print(all())
print(pcall(function() return a .. b, -a end))

--- tables become callable
local mt = {}
local t = setmetatable({}, mt)
local function call(...) return t(...) end
print(pcall(call, 1))
run("(...).__call = function(self, ...) return select('#', ...), ... end", mt)
print(call(1, nil, 3))

--- writes are intercepted
local t, seen = {}, {}
local function write(k, v) t[k] = v return rawget(t, k) end
print(write("a", 1))
run("local t, seen = ... setmetatable(t, { __newindex = function(_, k, v) seen[#seen + 1] = k .. '=' .. tostring(v) end })", t, seen)
print(write("a", 2), write("b", 3))
print(table.concat(seen, " "))
run("local t, seen = ... setmetatable(t, { __newindex = seen })", t, seen)
print(write("c", 4), seen.c)

--- a field at a fixed place is removed and its write is intercepted
local mt = {}
local t = setmetatable({ x = 1, y = 2 }, mt)
local function bump() t.x = (t.x or 0) + 1 return t.x end
print(bump())
run("local t, mt = ... t.x = nil mt.__newindex = function(t, k, v) rawset(t, k, v * 100) end", t, mt)
print(bump(), bump())

--- a handler changes the type of the field being read
local mt = { __index = function(t, k) return 1 end }
local t = setmetatable({}, mt)
local function sum() local s = 0 for i = 1, 4 do s = s + t[i] end return s end
print(sum())
run("local n = 0 (...).__index = function(t, k) n = n + 1 if n == 3 then return '0x10' end return n end", mt)
print(sum())

--- a handler of loaded code changes a fact in the middle of an expression
rate = 2
local t = setmetatable({}, { __index = function(_, k) return k end })
local function price(n) return rate * t[n] + rate end
print(price(3))
run("getmetatable(...).__index = function(_, k) rate = 'x' .. k rate = 10 rate = 0.5 return k end", t)
print(price(3), price(4))

--- a handler of a pure operator changes a global
unit = 1
local mt = { __add = function(a, b) return 5 end }
local v = setmetatable({}, mt)
local function twice() local a = v + 1 local b = unit local c = v + 1 return a + b + c + unit end
print(twice())
run("(...).__add = function() unit = unit .. '0' return 7 end", mt)
print(twice())

--- the metatable is protected
local t = setmetatable({}, { __metatable = "locked" })
local function get() return getmetatable(t) end
print(get())
print(pcall(run, "setmetatable(..., {})", t))
print(get())

--- a protected field appears in a known metatable
local mt = {}
local t = setmetatable({}, mt)
local function get() return getmetatable(t) == mt, pcall(setmetatable, t, mt) == true end
print(get())
run("(...).__metatable = 'mine'", mt)
print(get())
print(getmetatable(t))

--- tostring is given a handler
local mt = {}
local t = setmetatable({}, mt)
local function show() return (tostring(t):gsub("0x%x+", "address")) end
print(show())
run("(...).__tostring = function() return 'shown' end", mt)
print(show())

--- __index becomes a chain of both sides
local Base = { deep = "deep" }
local Middle = setmetatable({}, { __index = Base })
local top = setmetatable({}, { __index = Middle })
local function get() return top.deep, top.shallow end
print(get())
run("local Middle = ... setmetatable(Middle, { __index = function(t, k) return k .. ' of loaded code' end })", Middle)
print(get())

--- a metatable used by many is emptied
local mt = { __index = { a = 1 }, __len = function() return 3 end }
local list = {}
for i = 1, 3 do list[i] = setmetatable({}, mt) end
local function sum() local s = 0 for i = 1, 3 do s = s + (list[i].a or 0) end return s end
print(sum())
run("for k in pairs(...) do (...)[k] = nil end", mt)
print(sum())

--- a finalizer of loaded code changes a global
flag = 1
local function read(n) local s = 0 for i = 1, n do s = s + flag end return s end
print(read(3))
run("local p = newproxy(true) getmetatable(p).__gc = function() flag = 'collected' end")
collectgarbage() collectgarbage()
print(flag == "collected" or flag == 1, pcall(function() return #(flag .. "") > 0 end))

--- a finalizer of loaded code changes a global while a compiled loop makes garbage
flag = 1
flag = 2
flag = 1
held = {}
local kept = {}
local function sum(n)
  local s = 0
  for i = 1, n do
    held[i] = nil
    kept[i % 10 + 1] = { i }
    s = s + flag
  end
  return s
end
print(sum(100))
run([[for i = 1, 100 do
    held[i] = newproxy(true)
    getmetatable(held[i]).__gc = function() if i == 50 then flag = "3" end end
  end]])
local s = sum(100)
print(s >= 100 and s <= 300)
collectgarbage()
print(flag, sum(1))

--- a finalizer of loaded code changes a global when a compiled function collects
flag = 1
flag = 2
flag = 1
held = {}
local function collect() held[1] = nil collectgarbage() return flag * 2 end
print(collect())
run("held[1] = newproxy(true) getmetatable(held[1]).__gc = function() flag = '3' end")
print(collect())

--- a finalizer of loaded code fails when a compiled function collects
held = {}
local function collect() held[1] = nil local ok, e = pcall(collectgarbage) return ok, type(e) end
print(collect())
run("held[1] = newproxy(true) getmetatable(held[1]).__gc = function() error({}) end")
print(collect())
print(collect())

--- a finalizer of loaded code runs when a compiled function makes a userdata
flag = 1
flag = 2
flag = 1
local function sum(n) local s = 0 for i = 1, n do newproxy(Model) s = s + flag end return s end
run("Model = newproxy(true) getmetatable(Model).__gc = function() flag = '3' end")
local s = sum(100)
print(s >= 100 and s <= 300)
collectgarbage()
print(flag, sum(1))

--- the values of a known table become weak
local meta = {}
local function make(n) return setmetatable({ sub = { v = n } }, meta) end
held = make(10)
local other = make(20)
local function read() return held.sub.v end
print(read(), other.sub.v)
run("getmetatable(held).__mode = 'v' collectgarbage() collectgarbage()")
print(pcall(read))
print(pcall(function() return other.sub end))

--- the values of a known table with items and functions become weak
local meta = {}
local function make(n) return setmetatable({ f = function() return n end, { n } }, meta) end
held = make(10)
local other = make(20)
local function call() return held.f() end
local function first() return held[1][1] end
print(call(), first(), other.f(), other[1][1])
run("getmetatable(held).__mode = 'v' collectgarbage() collectgarbage()")
print(pcall(call))
print(pcall(first))

--- a known table gets a metatable of loaded code that makes its values weak
local function make(n) return { sub = { v = n } } end
held = make(10)
local other = make(20)
local function read() return held.sub.v end
print(read(), other.sub.v)
run("setmetatable(held, { __mode = 'v' }) collectgarbage() collectgarbage()")
print(pcall(read))

--- a weak table of loaded code sees what variables hold until their blocks end
run([[
  local weak = setmetatable({}, { __mode = "v" })
  function keep(o) weak[1] = o end
  function there() collectgarbage() return weak[1] ~= nil end
]])
local function variable(n) local x = { n } keep(x) local a = there() return a end
print(variable(1), variable(2))
local function parameter(x) keep(x) local a = there() return a end
print(parameter({ 1 }), parameter({ 2 }))
local function captured(n) local x = { n } local function get() return x end keep(x) local a = there() return a, get end
print((captured(1)), (captured(2)))
local function replaced(n) local x = { n } keep(x) x = n local a = there() return a end
print(replaced(1), replaced(2))
local function given(x) keep(x) local a = there() x = nil return a, there() end
print(given({ 1 }))
print(given({ 2 }))
local function block(n) do local x = { n } keep(x) print(there()) end local a = there() return a end
print(block(1), block(2))
local function loop() for i, x in ipairs({ { 1 }, { 2 } }) do keep(x) print(i, there()) end end
loop()
local function rounds()
  for i = 1, 2 do
    local x = { i }
    if i == 1 then keep(x) else print(i, there()) end
  end
  for i = 1, 2 do do local x = { i } keep(x) end print(i, there()) end
end
rounds()
do local x = { 5 } keep(x) print(there()) end
print(there())

--- finalizers of the program run while its compiled code makes garbage
local gone = 0
local function proxy() local p = newproxy(true) getmetatable(p).__gc = function() gone = gone + 1 end end
run("x = 1")
for i = 1, 50 do proxy() end
local function wait()
  local rounds = 0
  while gone < 49 and rounds < 1e6 do local t = { rounds } rounds = rounds + 1 end
  return gone >= 49
end
print(wait())

--- a finalizer of the program goes by what loaded code changed
total, step = 0, 1
local function count() total = total + step end
local function proxy() local p = newproxy(true) getmetatable(p).__gc = count end
for i = 1, 10 do proxy() end
collectgarbage()
print(total)
run("step = '2'")
for i = 1, 10 do proxy() end
local function garbage() local s = 0 for i = 1, 1e5 do local t = { i } s = s + #t end return s end
print(garbage())
collectgarbage()
print(total, type(total))
run("total = 'text'")
proxy()
print(pcall(function() collectgarbage() return garbage() end))

--- finalizers of the program and of loaded code run while compiled code makes garbage
local own, order = 0, {}
local function proxy() local p = newproxy(true) getmetatable(p).__gc = function() own = own + 1 end end
flag = 1
run("function strange() local p = newproxy(true) getmetatable(p).__gc = function() flag = flag + 0.5 end end")
for i = 1, 10 do proxy() strange() end
local function garbage() local s = 0 for i = 1, 1e5 do local t = { i } s = s + #t * flag end return s >= 1e5 end
print(garbage())
collectgarbage()
print(own, flag)

--- a finalizer of the program calls what loaded code replaced, while compiled code makes garbage
limit = 5
limit = 10
function hook() end
local function proxy() local p = newproxy(true) getmetatable(p).__gc = function() hook() end end
local function work() local s = 0 for i = 1, 1e5 do local t = { i } s = s + limit * #t end return s end
proxy()
print(work())
run("hook = function() limit = '10' end")
for i = 1, 10 do proxy() end
print(work())
collectgarbage()
print(work(), type(limit))

--- a finalizer of the program runs loaded code, while compiled code makes garbage
limit = 5
limit = 10
local text = "limit = '10'"
local function proxy() local p = newproxy(true) getmetatable(p).__gc = function() run(text) end end
local function work() local s = 0 for i = 1, 1e5 do local t = { i } s = s + limit * #t end return s end
print(work())
for i = 1, 10 do proxy() end
print(work())
collectgarbage()
print(work(), type(limit))

--- finalizers of the program wait for a younger one of loaded code
local order = {}
local function proxy() local p = newproxy(true) getmetatable(p).__gc = function() order[#order + 1] = "own" end return p end
run("function strange(note) local p = newproxy(true) getmetatable(p).__gc = note return p end")
local function garbage() local n = 0 for i = 1, 200 do n = n + #(("a"):rep(10000) .. i) end return n end
local function both()
  local first, second, third = proxy(), strange(function() order[#order + 1] = "loaded" end), proxy()
  return first ~= second and second ~= third
end
print(both(), garbage())
collectgarbage()
print(table.concat(order, " "))

--- a finalizer of loaded code takes that of an older userdata away
local ran = 0
local function proxy() local p = newproxy(true) getmetatable(p).__gc = function() ran = ran + 1 end return p end
local function garbage() local n = 0 for i = 1, 200 do n = n + #(("a"):rep(10000) .. i) end return n end
local function both()
  local first = proxy()
  meta = getmetatable(first)
  local second = run("local p = newproxy(true) getmetatable(p).__gc = function() meta.__gc = nil end return p")
  return first ~= second
end
proxy()
collectgarbage()
print(ran)
print(both(), garbage())
collectgarbage()
print(ran)
