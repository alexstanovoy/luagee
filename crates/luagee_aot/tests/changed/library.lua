-- Loaded code changes the library that compiled code relies on. Every case is a program of its own, after these lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end

--- a function of math is replaced
local function wave(x) return math.floor(math.sin(x) * 100) end
print(wave(1))
run("math.sin = function(x) return x * 10 end")
print(wave(1))
run("math.floor = function(x) return 'floor of ' .. x end")
print(wave(1))

--- a local keeps the function there was
local floor, insert = math.floor, table.insert
local function use(x) local t = {} insert(t, floor(x)) return t[1] end
print(use(2.5))
run("math.floor = nil table.insert = nil")
print(use(2.5), math.floor, table.insert)

--- table.insert is taken away
local function push(t, v) table.insert(t, v) return #t end
print(push({}, 1))
run("table.insert = nil")
print(pcall(push, {}, 1))

--- a function is replaced inside a loop that calls it
local function loop(n)
  local s = 0
  for i = 1, n do
    s = s + math.max(i, 3)
    if i == 4 then run("local max = math.max math.max = function(a, b) return max(a, b) * 100 end") end
  end
  return s
end
print(loop(6))

--- type and tostring are replaced
local function name(v) return type(v) .. ":" .. tostring(v) end
print(name(1))
run("local old = type type = function(v) return '<' .. old(v) .. '>' end")
print(name(1))
run("tostring = function() return 'anything' end")
print(name(1))

--- pairs and next and ipairs are replaced
local function keys(t) local s = "" for k in pairs(t) do s = s .. k end return s end
local function items(t) local s = "" for i, v in ipairs(t) do s = s .. i .. v end return s end
local function first(t) return (next(t)) end
print(keys({ "a" }), items({ "a", "b" }), first({ "a" }))
run("pairs = function(t) return function(_, k) if not k then return 'only' end end, t end")
run("ipairs = function(t) return function(_, i) if i < 1 then return i + 1, 'x' end end, t, 0 end")
run("next = function() return 'next' end")
print(keys({ "a" }), items({ "a", "b" }), first({ "a" }))

--- constants of the library change
local function area(r) return math.floor(math.pi * r * r) end
local function modern() if _VERSION == "Lua 5.1" then return "old" end return _VERSION end
print(area(2), modern())
run("math.pi = 3 _VERSION = 'Lua 9'")
print(area(2), modern())

--- huge is no longer the largest
local function least(t) local m = math.huge for i = 1, #t do if t[i] < m then m = t[i] end end return m end
print(least({ 5, 3, 9 }))
run("math.huge = 4")
print(least({ 5, 7, 9 }))

--- pcall and error are replaced
local function safe(f) local ok, e = pcall(f) return ok, tostring(e) end
local function bad() error("bad", 0) end
print(safe(bad))
run("local real = pcall pcall = function(f) return 'called', (select(2, real(f))) end")
print(safe(bad))
run("error = function(m) return m end")
print(safe(bad))

--- a library is replaced as a whole
local function use() return string.rep("ab", 2), math.abs(-1) end
print(use())
run("local old = string string = { rep = function(s, n) return old.rep(s, n) .. '!' end } math = nil")
print(pcall(use))
print(("still a method"):upper())

--- a library gets a metatable
local function odd() return math.unheard_of end
print(odd())
run("setmetatable(math, { __index = function(_, k) return 'math has no ' .. k end })")
print(odd(), math.abs(-2))

--- a library gets a new function that static code asks for
local function shout(s) if string.shout then return string.shout(s) end return s end
print(shout("a"))
run("function string.shout(s) return s:upper() .. '!' end")
print(shout("a"), ("b"):shout())

--- a method of strings is replaced
local function trim(s) return s:sub(2, 3) .. #s:rep(2) end
print(trim("abcd"))
run("string.sub = function(s, a, b) return a .. '-' .. b end")
print(trim("abcd"))

--- the metatable of strings looks elsewhere
local function use(s) return s:len(), s.unheard_of, pcall(function() return s:upper() end) end
print(use("abc"))
run("getmetatable('').__index = function(s, k) return k == 'len' and function() return 'length of ' .. s end or k end")
print(use("abc"))

--- strings learn to add and to be called
local function add(a, b) return a + b end
local function call(s, x) return s(x) end
print(pcall(add, "1", "2"))
print(pcall(call, "f", 1))
run("local mt = getmetatable('') mt.__add = function(a, b) return a .. '+' .. b end mt.__call = function(s, x) return s .. '(' .. x .. ')' end")
print(pcall(add, "x", "2"))
print(add("1", "2"))
print(call("f", 1))

--- a library function compiled code holds in a table is replaced only at its name
local ops = { up = string.upper, down = string.lower }
local function apply(name, s) return ops[name](s) end
print(apply("up", "aB"), apply("down", "aB"))
run("string.upper = function() return 'replaced' end")
print(apply("up", "aB"), string.upper("aB"))

--- setmetatable and getmetatable and rawget are replaced
local function make() return setmetatable({}, { __index = function() return "indexed" end }) end
print(make().x, rawget(make(), "x"), getmetatable(make()) ~= nil)
run("setmetatable = function(t) return t end getmetatable = function() return nil end rawget = function() return 'raw' end")
print(make().x, rawget(make(), "x"), getmetatable(make()) ~= nil)

--- string.format is replaced where its form was known
local function show(n) return string.format("%d of %s", n, "ten") end
print(show(3))
run("string.format = function(f, ...) return f .. select('#', ...) end")
print(show(3))

--- coroutine.wrap is replaced
local function numbers() local s = 0 for v in coroutine.wrap(function() for i = 1, 3 do coroutine.yield(i) end end) do s = s + v end return s end
print(numbers())
run("local wrap = coroutine.wrap coroutine.wrap = function(f) local g = wrap(f) return function() local v = g() return v and v * 10 end end")
print(numbers())

--- loadstring is replaced
local function double(x) return x * 2 end
print(double(2), run("return 1"))
run("loadstring = function(text) return function() return 'would run ' .. #text end end")
print(double(2), type(run("return 1")))

--- require gives what loaded code put there
print(pcall(require, "no_such_module"))
run("package.loaded.no_such_module = { name = 'made up' }")
print(require("no_such_module").name)
run("package.preload.another = function(name) return { name = name .. ' preloaded' } end")
print(require("another").name)
run("package.loaded.another = nil package.preload.another = function() return { name = 'again' } end")
print(require("another").name)
