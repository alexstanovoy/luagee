-- Loaded code calls and changes functions that were compiled. Every case is a program of its own, after these lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end

--- a function is called with values of every type
function add(a, b) return a + b end
local function known() return add(1, 2) end
print(known())
print(run("return add(1.5, 2)"), run("return add('10', 2)"))
print(run("return pcall(add, 1)"))
print(run("return pcall(add, {}, 2)"))
print(run("return add(setmetatable({}, { __add = function() return 'handled' end }), 2)"))
print(known())

--- a function is called with too few and too many arguments
function shape(a, b, c) return a, b, c end
print(shape(1, 2, 3))
print(run("return shape()"))
print(run("return shape(1, 2, 3, 4, 5)"))
print(run("return select('#', shape(1))"))

--- a function that takes any number of arguments is called
function count(...) return select("#", ...), (...) end
print(count(1, 2))
print(run("return count()"))
print(run("return count(nil, nil)"))
print(run("local t = {} for i = 1, 200 do t[i] = i end return count(unpack(t))"))

--- a method is called on something else
local Class = {} Class.__index = Class
function Class:get() return self.value * 2 end
local object = setmetatable({ value = 4 }, Class)
print(object:get())
print(run("return (...).get({ value = 'x' == 'x' and 5 })", Class))
print(run("return pcall((...).get, 7)", Class))
print(run("return pcall((...).get, { value = {} })", Class))
print(object:get())

--- a function changes a table of loaded code
function fill(t, n) for i = 1, n do t[i] = i * i end t.n = n return t end
print(#fill({}, 3))
print(run("local t = fill({ n = 'before', x = 1 }, 4) return #t, t.n, t.x, t[4]"))
print(run("local log = '' local t = fill(setmetatable({}, { __newindex = function(t, k, v) log = log .. k .. ' ' end }), 2) return log, #t"))

--- a function keeps what loaded code gives it
local kept
function keep(v) kept = v end
keep(1)
local function read() return kept end
print(read())
run("keep('text')") print(read())
run("keep({ 1, 2, 3 })") print(#read())
run("keep(nil)") print(read())

--- a function gives loaded code its own closures
function counter() local n = 0 return function(by) n = n + (by or 1) return n end end
local mine = counter()
print(mine(), mine(2))
print(run("local c = counter() c() c(2.5) return c('4')"))
print(run("return (...)('10')", mine), mine())
print(run("return pcall(..., {})", mine))
print(mine())

--- captured variables are shared between closures of both sides
function pair() local v = 1 return function() return v end, function(x) v = x end end
local get, set = pair()
set(2) print(get() + 1)
run("(...)('a string')", set) print(get())
run("(...)(nil)", set) print(get())
set(5) print(get() + 1)

--- the environment of a function is replaced
name = "global"
local function who() return name end
print(who())
run("setfenv(..., { name = 'environment' })", who)
print(who(), name)

--- a function without globals gets an environment and says so
local function plain(x) return x + 1 end
print(plain(1), getfenv(plain) == _G)
run("setfenv(..., { marked = true })", plain)
print(plain(1), getfenv(plain).marked, getfenv(plain) == _G)

--- the environment of the caller is replaced while it runs
name = "global"
local replace = run("return function(name) setfenv(2, setmetatable({ name = name }, { __index = _G })) end")
local function who(new) local before = name replace(new) return before, name end
print(who("replaced"))
print(who("again"))
print(name)

--- the environment of one of two closures is replaced
name = "global"
local function make() return function() return name end end
local a, b = make(), make()
print(a(), b())
run("setfenv(..., { name = 'only one' })", a)
print(a(), b(), make()())

--- the environment of later chunks is replaced
name = "global"
local function who() return name end
run("setfenv(0, setmetatable({ name = 'of the thread' }, { __index = _G }))")
print(who(), name, run("return name"))

--- a function made after its maker's environment was replaced
name = "global"
local function make() return function() return name end end
print(make()())
run("setfenv(..., { name = 'inherited' })", make)
print(make()())

--- a constructor that ran once runs again
local function build() return { n = 0, items = { 1, 2 } } end
local one = build()
one.n = one.n + 1
Build = build
print(one.n, #one.items)
print(run("local two = Build() two.n = two.n + 5 two.items[3] = 'x' return two.n, #two.items"))
print(one.n, #one.items, one.items[3])

--- a set-up function that ran once runs again
local state = 0
local function setup() local own = { calls = 0 } state = state + 1 function touch() own.calls = own.calls + 1 return own.calls, state end end
setup()
print(touch()) print(touch())
Setup = setup
run("Setup()")
print(touch()) print(touch())
run("Setup() Setup()")
print(touch())

--- compiled functions are compared and used as keys
function f() return 1 end
local g = f
local names = { [f] = "f" }
print(names[g], f == g)
print(run("local names = ... return names[f], f == ..., type(f)", names))
run("names = ... names[f] = nil", names)
print(names[g])

--- a function is called from outside while it runs
function nest(n) if n == 0 then return "bottom" end return run("return nest(...)", n - 1) .. n end
print(nest(4))
print(run("return nest(2) .. nest(1.0)"))

--- a function's facts break while it runs in the evaluator
factor = 2
function scale(x) local a = x * factor run("factor = factor .. '1'") return a + x * factor end
print(scale(3))
print(factor)
print(scale(3))

--- arguments of every kind go through a function of functions
function map(f, t) local r = {} for i = 1, #t do r[i] = f(t[i]) end return r end
print(table.concat(map(function(x) return x * 2 end, { 1, 2, 3 }), " "))
print(run("return table.concat(map(string.upper, { 'a', 'b' }), ' ')"))
print(run("return pcall(map, nil, { 1 })"))
print(run("return #map(print, {})"))

--- a function returns other things than before
function make() return Template end
Template = { size = 1 }
local function size() return make().size end
print(size())
run("Template = { size = 'large' }") print(size())
run("Template = 'text'") print(size())
run("Template = nil") print(pcall(size))

--- string.dump and info of compiled functions
function known(a) return a end
print(run("local i = debug.getinfo(known) return i.short_src, i.linedefined, i.what"))
print(run("return pcall(string.dump or error, known) == false"))

--- a ring of calls among functions that know nothing of each other
function first(n) if n > 0 then return 1 + hook(n - 1) end return 0 end
function second(n) return 1 + first(n) end
run("hook = second")
print(first(10))
print(pcall(first, 1e7))
local t = setmetatable({}, { __index = function(t, k) return hook(k) end })
local function look(k) return t[k] end
rawset(_G, "looks", look)
run("hook = function(k) return looks(k) end")
print(pcall(look, "x"))
run("hook = looks")
print(pcall(look, "x"))
run("hook = first")
print(pcall(first, 5e6))
print(select("#", pcall(coroutine.wrap(first), 5e6)))

--- a function is called with more arguments than it names, of another kind
function area(...) local first, second = ... return first * second end
print(area(1, 2), area(3, 4))
print(run("return area('3', 2)"))
print(run("return pcall(area, {}, 2)"))
print(run("return pcall(area)"))

--- a function is called before the variable it reads is set
local x
local function reader() return x + 1 end
function give(flag) if flag then return reader end return 0 end
print(give(false))
run("print(pcall(give(true)))")
x = 41
print(reader(), reader())

--- a function is called before the function it calls is there
local callee
local function caller() return callee() end
function give(flag) if flag then return caller end return 0 end
print(give(false))
run("print(pcall(give(true)))")
callee = function() return 777 end
print(caller(), caller())

--- a function that was found at its level is called before the variable it reads is set
local x
local function reader(first)
  if first then assert(loadstring("found = debug.getinfo(2, 'f').func --" .. tostring(1)))() return 0 end
  return x + 1
end
reader(true)
run("print(pcall(found, false))")
x = 41
print(reader(false), reader(false))

--- a branch never taken calls a function before the variable it reads is set
local x
local function reader() return x + 1 end
function start(flag) if flag then return reader() end return 0 end
print(start(false))
run("print(pcall(start, true))")
x = 41
print(reader(), start(false))

--- a function that runs once is run again before what follows it is set
local x
local function reader() return x + 1 end
function once() return function() return reader() end end
kept = once()
run("print(pcall(once()))")
x = 41
print(reader(), kept())

--- a shared variable is read before it is set to a number
local x
state = 1
function read() if state == 1 then return x + 1 end return x end
run("state = 2 print(pcall(read))")
x = 41
print(read(), state)

--- a shared variable's type is asked for before it is set to a number
local x
state = 1
function read() return x + 1 end
function ask() return type(x), tostring(x) end
run("state = 2 print(ask())")
x = 41
print(read(), ask())

--- a variable of its own is read before it is set, where only a change leads
state = 1
local whole, part, sure, text
run("state = 2")
if state ~= 1 then print(whole, part, sure, text) end
whole, part, sure, text = 41, 2.5, true, "set"
print(whole + 1, part * 2, sure, text)

--- a variable set in one branch only is read where only a change leads
state = 1
local function set(n)
  local whole, sure
  if n > 5 then whole = n sure = true end
  run("state = state + 0.5")
  if state ~= 1 then print(whole, sure) end
  return n
end
set(1)
set(9)

--- a function is made that uses a flag all calls so far agreed on
function make(x) return function() return x end end
local first, second = make(true), make(true)
print(first(), second())
run("print(make(false)(), make(nil)(), make(true)())")
run("print(make('text')(), make(0)())")

--- a function is made that uses a number all calls so far agreed on, which only it reads
function make(x) return function() return x end end
make(42) make(42)
run("print(make(99)(), make(42)(), make('42')(), make(-0)())")

--- a function is made that uses what a global held all along, which only it reads
total = 42
function make() local x = total return function() return x end end
make() make()
run("total = 99 print(make()())")
run("total = 42 print(make()())")

--- numbers of a function that are not set yet are nil where only a change leads
state = 1
local function set(n)
  local whole, part, sure
  run("state = 2")
  if state ~= 1 then print(whole, part, sure) end
  whole, part, sure = n, n / 2, n > 1
  run("state = 3")
  if state ~= 1 then print(whole, part, sure) end
  return state == 1 and whole + part
end
print(set(1), set(5))

--- a variable that is only ever one thing is nil until it is set
state = 1
local function set()
  local name, print_it
  run("state = 2")
  if state ~= 1 then print(name, print_it) end
  name, print_it = "name", print
  run("state = state + 1")
  if state ~= 1 then print_it(name) end
  if state == 1 then print_it(name) end
end
set()
set()

--- a number a loop sets is nil before it
state = 1
local function find(list)
  local at
  for i = 1, #list do
    run("state = state + 1")
    if state ~= 1 then print(i, at) end
    if list[i] == 7 then at = i end
  end
  return at
end
print(find({ 5, 7, 9 }), find({ 7, 7 }))

--- variables a loop sets are nil in its first round and set in the next
state = 1
local first, last, sure
local function shown() return first and first(), last and last(), sure end
local function hold(n) return function() return n end end
for i = 1, 3 do
  local f = hold(i)
  run("state = state + 1")
  if state ~= 1 then print(i, first and first(), last and last(), sure, shown()) end
  if first then last = f else first = f end
  sure = true
end
print(first(), last(), shown())
local function find(count)
  local first, last, sure
  for i = 1, count do
    local f = hold(i)
    run("state = state + 1")
    if state ~= 1 then print(i, first and first(), last and last(), sure) end
    if first then last = f else first = f end
    sure = true
  end
  return first(), last(), sure
end
print(find(2))
print(find(3))

--- a function that runs once is run again, and functions in it name themselves
function once(all)
  if all then
    local function down(n)
      local next = function() return down(n - 1) end
      if n == 0 then return down end
      return next()
    end
    return down(3) == down, pcall(down, 2)
  end
  local function up(n) if n == 0 then return up end return (function() return up(n - 1) end)() end
  return up(3) == up
end
print(once())
run("local same, ok, down = once(true) print(same, ok, down(1) == down)")
run("print(once())")
