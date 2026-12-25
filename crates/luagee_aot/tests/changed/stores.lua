-- Every way loaded code, or a function that no longer runs as compiled, stores something, into a place that compiled code
-- reads and nothing else changes. Every case is a program of its own, after these lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end

--- a field in a constructor
limit = 5
local function make() return { speed = limit, name = "a" } end
local function twice(p) return p.speed * 2 end
print(twice(make()))
run("limit = 'fast'")
print(pcall(twice, make()))
run("limit = '7'")
print(twice(make()))

--- an item in a constructor
limit = 5
local function make() return { limit, 1 } end
local function sum(t) return t[1] + t[2] end
print(sum(make()))
run("limit = '7'")
print(sum(make()))
run("limit = {}")
print(pcall(sum, make()))

--- the items in a constructor that come from a call
limit = 5
local function both() return limit, 1 end
local function make() return { both() } end
local function sum(t) return t[1] + t[2] end
print(sum(make()))
run("limit = '7'")
print(sum(make()))
run("limit = {}")
print(pcall(sum, make()))

--- the items in a constructor whose number nobody knows
limit = 5
local function make(...) return { ... } end
local function sum(t) local s = 0 for _, v in ipairs(t) do s = s + v end return s end
local function all() return sum(make(limit, 1)) end
print(all())
run("limit = '7'")
print(all())
run("limit = {}")
print(pcall(all))

--- a field a function sets
limit = 5
local function set(p) p.speed = limit end
local function twice(p) return p.speed * 2 end
local p = { speed = 1 }
set(p) print(twice(p))
run("limit = '7'")
set(p) print(twice(p))

--- a library module that is asked for
local function there() return type(package.loaded["string.buffer"]) end
print(there())
run("require('string.buffer')")
print(there())

--- a part of a library that is asked for
local function there() return type(table.new), type(table.clear) end
print(there())
run("require('table.new') require('table.clear')")
print(there())

--- what a module gives
package.preload.made = function() return { value = 1 } end
local function value() local made = package.loaded.made return made and made.value + 1 end
print(require("made").value, value())
run("package.loaded.made = nil package.preload.made = function() return { value = '5' } end require('made')")
print(value())

--- that a module gave nothing
local function there() return package.loaded.quiet end
print(there())
run("package.preload.quiet = function() end require('quiet')")
print(there())

--- the metatable of a module that sees the globals
local Module = { own = 1 }
local function others() return Module.own, Module.print, getmetatable(Module) ~= nil end
print(others())
run("package.seeall(...)", Module)
print(Module.own, Module.print == print, getmetatable(Module) ~= nil, select(2, others()) == print)

--- the globals behind a module that has a metatable
local meta = {}
local Module = setmetatable({ own = 1 }, meta)
local function others() return Module.print, meta.__index end
print(others())
run("package.seeall(...)", Module)
local one, other = others()
print(one == print, other == _G)

--- the metatable of a userdata
Box = newproxy(true)
getmetatable(Box).tag = 1
local function tag(box) return getmetatable(box).tag + 1 end
print(tag(Box))
run("Box = newproxy(true) getmetatable(Box).tag = '5'")
print(tag(Box))

--- the metatable of a userdata that no compiled code made
local function kind(box) local meta = getmetatable(box) return meta and meta.kind end
print(kind(newproxy()), kind("text"))
run("Box = newproxy(true) getmetatable(Box).kind = 'boxed'")
print(kind(Box))

--- an item at the end of a list
local list = { 1, 2 }
local function sum() local s = 0 for i = 1, #list do s = s + list[i] end return s end
print(sum())
run("table.insert(..., '5')", list)
print(sum())

--- an item in the middle of a list
local list = { 1, 2 }
local function sum() local s = 0 for i = 1, #list do s = s + list[i] end return s end
print(sum())
run("table.insert(..., 2, '5')", list)
print(sum())

--- items moved from another list
local list = { 1, 2 }
local function sum() local s = 0 for i = 1, #list do s = s + list[i] end return s end
print(sum())
run("table.move({ '5', '6' }, 1, 2, 2, ...)", list)
print(sum())

--- a field moved from another table under a number
local list = { 1, 2 }
local function sum() local s = 0 for _, v in pairs(list) do s = s + v end return s end
print(sum())
run("local list = ... rawset(list, 2.5, 10) rawset(list, 'x', '20')", list)
print(sum())

--- nothing where a table was cleared
local point = { x = 1, y = 2 }
local function sum() return point.x + point.y end
print(sum())
run("require('table.clear')(...)", point)
print(pcall(sum))
print(point.x, next(point))

--- a value a coroutine is resumed with
local got
thread = coroutine.create(function() local a = coroutine.yield() got = a end)
coroutine.resume(thread)
local function kind() return type(got) end
print(kind())
run("coroutine.resume(thread, 'text')")
print(kind(), got)

--- a value a coroutine gives as it waits
local co = coroutine.wrap(function() coroutine.yield(1) run("coroutine.yield('2')") coroutine.yield(3) end)
local function twice() return co() * 2 end
print(twice())
print(twice())
print(twice())

--- a value a coroutine gives as it ends
thread = coroutine.create(function() coroutine.yield(1) return 2 end)
local function kind() local ok, v = coroutine.resume(thread) if type(v) == "table" then return "a table" end return ok and type(v) end
print(kind())
run("thread = coroutine.create(function() return {} end)")
print(kind())

--- the error a coroutine ends with
thread = coroutine.create(function() coroutine.yield(1) error("bad") end)
local function kind() local ok, v = coroutine.resume(thread) if type(v) == "table" then return "a table" end return ok and type(v) end
print(kind(), kind())
run("thread = coroutine.create(function() error({}) end)")
print(kind())

--- a table for a module inside another
local function there() return type(outer) end
print(there())
run("module('outer.inner')")
print(there(), type(outer.inner))

--- a module that is made and named
local function there() return package.loaded.made, made end
print(there())
run("module('made')")
print(there() == made, type(made), type((there())))

--- the names a module has
made = { value = 1 }
local function names() return made._NAME, made._PACKAGE, made._M, made.value end
print(names())
run("module('made')")
print(made._NAME, made._PACKAGE == "", made._M == made, (names()))

--- the metatable a decoded table has
local buffer = require("string.buffer")
local meta = { __index = { kind = "known" } }
local function through(options, value)
  local text = buffer.new(options):put(""):encode(value):tostring()
  return buffer.new(options):put(text):decode()
end
local function kind(t) return getmetatable(t).__index.kind .. "!" end
print(kind(through({ metatable = { meta } }, setmetatable({}, meta))))
through = run([[
  local buffer = require("string.buffer")
  return function(options)
    local other = { __index = { kind = 5 } }
    options.metatable[1] = other
    local text = buffer.new(options):encode(setmetatable({}, other)):tostring()
    return buffer.new(options):put(text):decode()
  end]])
print(kind(through({ metatable = { meta } })))

--- the operators of a decoded table
local buffer = require("string.buffer")
count = 1
local meta = { __add = function() return 1 end }
Buffer = buffer.new({ metatable = { meta } }):encode(setmetatable({}, meta))
local function add() local sum = Buffer:decode() + 1 return sum + count end
print(add())
run([[local other = { __add = function() count = "5" return 1 end }
  Buffer = require("string.buffer").new({ metatable = { other } }):encode(setmetatable({}, other))]])
print(add())

--- the operators of a decoded table that another function is given
local buffer = require("string.buffer")
count = 1
local meta = { __add = function() return 1 end }
Buffer = buffer.new({ metatable = { meta } }):encode(setmetatable({}, meta))
local function plus(t) local sum = t + 1 return sum + count end
local function add() return plus(Buffer:decode()) end
print(add())
run([[local other = { __add = function() count = "5" return 1 end }
  Buffer = require("string.buffer").new({ metatable = { other } }):encode(setmetatable({}, other))]])
print(add())

--- a captured variable
limit = 5
local speed = 1
local function set() speed = limit end
local function twice() return speed * 2 end
set() print(twice())
run("limit = '7'")
set() print(twice())
run("limit = {}")
set() print(pcall(twice))

--- a captured variable that got nil
found = true
local last = { value = 1 }
local function note(v) last = found and { value = v } or nil end
local function value() return last.value end
note(2) print(value())
run("found = false")
note(3) print(pcall(value))

--- the globals of a function that is made again
name = "global"
local function maker() return function() return name end end
local first = maker()
print(first())
run("setfenv(..., { name = 'other' })", maker)
local second = maker()
print(first(), second())

--- the globals of a function made once its maker's are others
name = "global"
local get
local function use() return get() end
run("setfenv(2, setmetatable({ name = 'of the chunk' }, { __index = _G }))")
get = function() return name end
print(use(), name)
local function late() return name end
local function later() return late() end
print(later())

--- the globals of a method made once its maker's are others
name = "global"
local Class = {}
Class.__index = Class
local function use(o) return o:get() end
local o = setmetatable({}, Class)
run("setfenv(2, setmetatable({ name = 'of the chunk' }, { __index = _G }))")
function Class:get() return name end
print(use(o), name)

--- the globals of the running coroutine
name = "global"
local function named() return getfenv(0).name end
print(named())
run("setfenv(0, { name = 'of the thread' })")
print(named())

--- the globals chunks have from now on
name = "global"
local function named() return loadstring("return name")() end
print(named())
run("setfenv(0, { name = 'of the thread' })")
print(named())

--- under a key that is no whole number
local set = { [1] = "a" }
local function keys() local s = 0 for k in pairs(set) do s = s + k end return s end
print(keys())
run("(...)[0.25] = 'b' (...)[-1] = 'c'", set)
print(keys())

--- under a key of another kind
local set = { a = 1, b = 2 }
local function longest() local n = 0 for k in pairs(set) do n = math.max(n, #k) end return n end
print(longest())
run("(...)[true] = 3", set)
print(pcall(longest))

--- under a name that is computed on both sides
local set = { a = 1, b = 2 }
local function get(k) return (set[k] or 0) + 1 end
print(get("a"), get("b"), get("z"))
run("(...)[('z'):rep(1)] = '9'", set)
print(get("a"), get("b"), get("z"))

--- under a long name that is made at run time
local set = { a_name_that_is_much_longer_than_most_names_and_kept_apart = 1 }
local function get() return set.a_name_that_is_much_longer_than_most_names_and_kept_apart + 1 end
print(get())
run("(...)[table.concat({ 'a_name_that_is_much_longer', 'than_most_names', 'and_kept_apart' }, '_')] = '9'", set)
print(get())

--- a function of its own kind for each call
local function numbers() local n = 0 return coroutine.wrap(function() while true do n = n + 1 coroutine.yield(n) end end) end
Next = numbers()
local function sum() return Next() + Next() end
print(sum())
run("local co = coroutine.wrap(function() while true do coroutine.yield('5') end end) Next = co")
print(sum())

--- a function of a chunk in place of the one like it
local source = "function pick() return %s end"
function pick() return 1 end
local function twice() return pick() * 2 end
print(twice())
run(source:format("'8'"))
print(twice())

--- an iterator that gives something else
Each = ("ab cd ef"):gmatch("%a+")
local function length() local word = Each() return word and word:len() end
print(length())
run("Each = ('ab'):gmatch('()b')")
print(pcall(length))

--- a key that is no whole number where others are counted
local set = { [1] = "a", [2] = "b" }
local function keys() local s = "" for k in pairs(set) do s = s .. k .. (k % 2 == 0 and "even" or "odd") .. ("x"):rep(k) end return s end
print(keys())
run("local set = ... set[1] = nil set[2] = nil set[2.5] = 'c'", set)
print(keys())

--- under a name that is computed on both sides, and mentioned on neither
local set = { a = 1, b = 2 }
local function twice(k) local v = set[k:rep(1)] return v and v * 2 end
print(twice("a"), twice("b"), twice("z"))
run("(...)[('z'):rep(2)] = '9'", set)
print(twice("a"), twice("b"), twice("zz"))

--- nothing where a function that is replaced would have set something
function setup() size = 3 end
run("setup = function() end")
setup()
local function get() return size * 2 end
print(pcall(get))

--- a field of a known table that compiled code got back, under its own hands
Config = { size = 1 }
Config.size = 2
local function put(get, v)
  local t = get()
  rawset(t, "size", v)
  return Config.size * 2
end
local function none() return {} end
print(put(none, 3))
print(put(run("return function() return Config end"), "5"))

--- the metatable of a known table that compiled code got back, under its own hands
Config = { size = 1 }
local function put(get, meta)
  setmetatable(get(), meta)
  return Config.color, Config.size
end
local function none() return {} end
print(put(none, {}))
print(put(run("return function() return Config end"), { __index = { color = "red" } }))

--- nothing in a known table that compiled code got back and clears itself
local clear = require("table.clear")
Config = { size = 1 }
Config.size = 2
local function wipe(get) clear(get()) return type(Config.size), Config.size end
local function none() return {} end
print(wipe(none))
print(pcall(wipe, run("return function() return Config end")))

--- items moved into a known list that compiled code got back
List = { 1, 2 }
local function fill(get, from)
  table.move(from, 1, #from, 1, get())
  local s = 0
  for i = 1, #List do s = s + List[i] end
  return s
end
local function none() return {} end
print(fill(none, { 3 }))
print(fill(run("return function() return List end"), { "5", "6", "7" }))

--- the globals behind a known table that compiled code got back
value = 123
local own = { x = 1 }
local function pass(t) return run("return ...", t) end
local function test() local t = pass(own) package.seeall(t) return own.value end
print(test())

--- the globals behind a table whose metatable is there already
value = 456
local meta = {}
local own = setmetatable({ x = 1 }, meta)
local function test() package.seeall(own) return meta.__index == _G, own.value end
run("return 1")
print(meta.__index, own.value)
print(test())

--- the globals behind a table whose metatable loaded code gave it
value = 789
local own = { x = 1 }
local function test() package.seeall(own) return own.value, getmetatable(own).__index == _G end
run("theirs = {} setmetatable(..., theirs)", own)
print(own.value)
print(test())

--- an item loaded code changes while the library moves items between known tables
local armed = false
local meta = { __eq = function() if armed then run("first[1] = '100'") end return false end }
first, second = setmetatable({ 10, 20 }, meta), setmetatable({ 30, 40 }, meta)
local function move(from, to) table.move(from, 1, 2, 2, to) end
function read() return second[2] + 1, type(second[2]) end
move(first, first) move(second, second)
print(read())
armed = true
move(first, second)
print(read())

--- a metatable loaded code changes while the library moves items between known tables
local armed = false
local meta = { __eq = function() if armed then run("first[1] = { 'table' }") end return false end }
first, second = setmetatable({ 10, 20 }, meta), setmetatable({ 30, 40 }, meta)
local function move(from, to) table.move(from, 1, 2, 2, to) end
function kind() local v = second[2] if v then return type(v) end return "nil" end
move(first, first) move(second, second)
print(kind())
armed = true
move(first, second)
print(kind())

--- the globals behind a known table that loaded code hands over
own = setmetatable({}, {})
word = "found"
function see(t) package.seeall(t) return own.word end
print(see(run("return {}")))
run("print(see(own))")
print(own.word, see(own))

--- the globals behind a table that only a branch never taken gives
local own = setmetatable({}, {})
word = "found"
function give(yes) if yes then return own end end
function see(t) package.seeall(t) return own.word end
print(give(false), see(run("return {}")))
run("print(see(give(true)))")
print(own.word)
