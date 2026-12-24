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
