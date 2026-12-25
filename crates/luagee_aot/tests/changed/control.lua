-- Facts break while compiled functions are in the middle of something. Every case is a program of its own, after these
-- lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end

--- in a comparator
weight = 1
local function sorted()
  local t, calls = { 5, 3, 8, 1, 9, 2 }, 0
  table.sort(t, function(a, b) calls = calls + 1 if calls == 4 then run("weight = '1'") end return a * weight < b * weight end)
  return table.concat(t, " "), weight
end
print(sorted())

--- in a comparator of loaded code
weight = 1
local t = { 5, 3, 8, 1 }
local function sorted(f) table.sort(t, f) return table.concat(t, " ", weight) end
print(sorted(run("return function(a, b) weight = 2 return a > b end")))
print(weight)

--- in a function that replaces matches
suffix = "!"
local function shout(s) return (s:gsub("%a+", function(w) if w == "b" then run("suffix = 7") end return w .. suffix end)) .. suffix end
print(shout("a b c"))

--- in an iterator
limit = 3
local function each(n) local i = 0 return function() i = i + 1 if i == 2 then run("limit = 2.5") end if i <= n then return i end end end
local function sum() local s = 0 for v in each(4) do s = s + v * limit end return s end
print(sum())

--- in an iterator of loaded code
total = 0
local function sum(f, s, c) for k, v in f, s, c do total = total + v end return total end
print(sum(ipairs({ 1, 2 })))
print(sum(run("return function(t, i) i = i + 1 if i == 3 then total = 'x' total = 0.5 end if t[i] then return i, t[i] end end, { 1, 2, 3, 4 }, 0")))

--- in a protected call that then fails
base = 10
local function risky() run("base = '20'") error({ code = base }) end
local function guarded() local ok, e = pcall(risky) return ok, e.code, base + 1 end
print(guarded())

--- in protected calls inside each other
base = 1
local function inner() run("base = base .. '5'") error("inner " .. base, 0) end
local function middle() local ok, e = pcall(inner) error(e .. " middle " .. base, 0) end
local function outer() local ok, e = pcall(middle) return e .. " outer " .. base + 1 end
print(outer())

--- in a handler of errors
base = 1
local function guarded() return xpcall(function() error("x", 0) end, function(e) run("base = {}") return e .. type(base) end) end
print(base, guarded())
print(type(base))

--- in a call at the end of a function
base = 1
local function last(n) return run("base = 'b' return ..., 'more'", n) end
local function calls(n) return last(n) end
local function uses() local a, b = calls(3) return a, b, base end
print(uses())

--- in a chain of calls at the ends of functions
step = 1
local function down(n) if n == 0 then return step end if n == 50 then run("step = 'changed'") end return down(n - 1) end
print(down(100), step)

--- in a deep recursion
unit = 1
local function deep(n) if n == 0 then run("unit = 0.5") return 0 end return deep(n - 1) + unit end
print(deep(150))
print(deep(10))

--- five thousand calls deep
unit = 1
local function deep(n) if n == 0 then run("unit = 0.5") return 0 end return deep(n - 1) + unit end
print(deep(5000))
print(deep(5000))

--- while a coroutine waits
rate = 2
local co = coroutine.wrap(function() for i = 1, 4 do coroutine.yield(i * rate) end return "done " .. rate end)
print(co(), co())
run("rate = '3'")
print(co(), co(), co())

--- while two coroutines wait for the same fact
rate = 2
local function worker(name) return coroutine.wrap(function() local s = 0 while true do s = s + rate coroutine.yield(name .. s) end end) end
local a, b = worker("a"), worker("b")
print(a(), b(), a(), b())
run("rate = 0.5")
print(a(), b(), a(), b())

--- a coroutine breaks the fact it relies on
rate = 1
local co = coroutine.create(function(x) local s = x + rate run("rate = 'r'") local y = coroutine.yield(s) return y .. rate end)
print(coroutine.resume(co, 1))
print(coroutine.resume(co, "again "))
print(coroutine.status(co))

--- loaded code yields through compiled frames
unit = 1
local function middle(n) local got = run("return coroutine.yield(...)", n) return got + unit end
local co = coroutine.wrap(function() local s = 0 for i = 1, 3 do s = s + middle(i) end return s end)
print(co(), co(10))
run("unit = 100")
print(co(20), co(30))

--- loaded code resumes a compiled coroutine with other values
local co = coroutine.create(function(a) while true do a = coroutine.yield(a) end end)
print(coroutine.resume(co, 1))
print(run("return coroutine.resume(..., 'text')", co))
print(coroutine.resume(co, 2))
print(run("return coroutine.resume(...)", co))
print(run("return coroutine.resume(..., {}) == true", co))

--- loaded code replaces a function between a coroutine's turns
function action(i) return "old " .. i end
local co = coroutine.wrap(function() for i = 1, 4 do coroutine.yield(action(i)) end end)
print(co(), co())
run("function action(i) return 'new ' .. i end")
print(co(), co())

--- in a metamethod inside a numeric loop
unit = 1
local v = setmetatable({}, { __add = function(_, n) if n == 3 then run("unit = unit / 2") end return n end })
local function loop() local s = 0 for i = 1, 5 do s = s + (v + i) * unit end return s end
print(loop())

--- in a loop with a step that is a fraction
unit = 1
local function loop() local s = "" for x = 0, 1, 0.25 do if x == 0.5 then run("unit = 'u'") end s = s .. x .. unit .. " " end return s end
print(loop())

--- in a loop that counts down
unit = 1
local function loop() local s = "" for i = 5, 1, -2 do s = s .. i * unit .. " " if i == 3 then run("unit = 10.5") end end return s end
print(loop())

--- in the condition of a while loop
go = 3
local function loop() local n = 0 while (run("go = go - 1 if go == 0 then go = false end return go")) do n = n + 1 end return n, go end
print(loop())

--- in the condition of a repeat loop that sees its block's variables
unit = 1
local function loop() local n = 0 repeat local x = n * 2 n = n + 1 until run("unit = unit .. '' return ... > 5", x) return n, unit end
print(loop())

--- in the middle of an argument list
unit = 1
local function three(a, b, c) return a .. "," .. b .. "," .. c end
local function call(x) return three(x + unit, run("unit = 'two' return 5"), unit) end
print(call(1))

--- in the middle of an arithmetic expression
unit = 3
local function calc(x) return (x + unit) * (run("unit = 0.5 return 2") + unit) - x * unit end
print(calc(4))

--- in the middle of a concatenation
unit = 3
local function join(x) return x .. unit .. run("unit = {} return 'm'") .. type(unit) .. x end
print(join("a"))

--- in the middle of a table constructor
unit = 3
local function make(x) return { x, unit, run("unit = 'late' return 'third'"), unit, name = unit, [x] = unit, run("return 1, 2, 3") } end
local t = make("k")
print(t[1], t[2], t[3], t[4], t.name, t.k, t[5], t[6], t[7])

--- in the middle of an assignment to several places
unit = 1
local t = { a = 0, b = 0 }
local function assign() t.a, t.b, unit = unit, run("unit = 'mid' return 9"), unit end
assign()
print(t.a, t.b, unit)

--- in the key of an assignment
unit = 1
local t = {}
local function assign() t[run("unit = 'v' return 'key'")] = unit end
assign()
print(t.key)

--- in the middle of and and or
unit = 1
local function choose(x) return x and run("unit = false return ...", x) and unit or run("unit = 'or' return nil") or unit end
print(choose(1))
print(choose(false))

--- in a comparison
unit = 1
local function test(x) if x + unit < run("unit = 100 return 50") then return "less", unit end return "not", unit end
print(test(5), test(5))

--- in a call that takes all results of another
unit = 1
local function all(...) return select("#", ...), ... end
local function call() return all(unit, run("unit = 'x' return 1, nil, 3")) end
print(call())
print(unit)

--- in a function with any number of arguments
unit = 1
local function vary(...) local a, b = ... run("unit = 'later'") return a, b, unit, select("#", ...), ... end
print(vary(1, nil, 3))

--- in a block with captured variables
unit = 1
local function closures()
  local list = {}
  for i = 1, 3 do local own = i * 10 list[i] = function() own = own + 1 return own .. unit end if i == 2 then run("unit = '-'") end end
  return list[1]() .. " " .. list[1]() .. " " .. list[2]() .. " " .. list[3]()
end
print(closures())

--- after which a variable is captured
unit = 1
local function later() local x = 5 run("unit = 'u'") local f = function() x = x + 1 return x end f() return x .. unit .. f() end
print(later())

--- in nested loops that are left early
unit = 1
local function loops()
  for i = 1, 3 do for j = 1, 3 do if i * j == 4 then run("unit = 'b'") break end if i == 3 then return i, j, unit end end end
end
print(loops())

--- in a method call on what a call returned
unit = 1
local Class = {} Class.__index = Class
function Class:get(x) return self.v + x + unit end
local function object() run("unit = 0.25") return setmetatable({ v = 1 }, Class) end
local function call(x) return object():get(x + unit) end
print(call(1))

--- by a static function that already runs in the evaluator
one, two = 1, 1
local function second() run("two = 'two'") return two end
local function first() local a = second() return a .. one end
run("one = 'one'")
print(first())
print(first(), two)

--- again and again
for i = 1, 5 do _G["fact" .. i] = i end
fact1, fact2, fact3 = 1, 2, 3
local function one() return fact1 end
local function two() return fact2 + one() end
local function three() return fact3 + two() end
print(three())
run("fact1 = 0.5") print(three())
run("fact2 = '2'") print(three())
run("fact3 = {}") print(pcall(three))
run("fact3 = 3") print(three())

--- in a function whose traceback is asked for
unit = 1
local function traced() local t = run("unit = 'x' return debug.traceback('here')") return t, unit end
local text = traced()
print((text:gsub("%[string.-%]", "[loaded]")))

--- while an error with a position is raised
unit = 1
local function check(x) run("unit = 'x'") if x then error("position") end return unit + 1 end
print(pcall(check, true))
print(pcall(check, false))

--- by an error of loaded code
unit = 1
local function failing() local ok, e = pcall(run, "unit = 'x' error('from below', 0)") return ok, e, unit end
print(failing())
print(failing())

--- with values only the stack holds
unit = 1
local function hold() local t = { "only here" } local s = "a" .. unit .. "b" run("unit = 'x' collectgarbage() collectgarbage()") return t[1], s, unit end
print(hold())

--- with a goto around the call
unit = 1
local function jumps()
  local n = 0
  ::again::
  n = n + 1
  if n == 2 then run("unit = 'g'") end
  if n < 4 then goto again end
  return n .. unit
end
print(jumps())

--- whose turn it is once a function was left after one that calls nobody the program did not know
state = 1
function callback() return 0 end
function levels() run("local lines = {} for level = 2, 9 do local i = debug.getinfo(level, 'S') if not i then break end lines[#lines + 1] = i.linedefined end print(table.concat(lines, ' '))") end
local function body() callback() coroutine.yield(1) end
local function inner() return coroutine.resume(coroutine.create(body)) end
function outer()
  local _, v = inner()
  if state == 1 then return v end
  levels()
  return v
end
print(outer())
run([[
  callback = function() state = 2 return 0 end
  local function own() local v = outer() return v end
  print(own())
]])

--- the calls under way are all there after a function that calls nobody the program does not know was left
state = 1
function levels() run("local lines = {} for level = 3, 9 do local i = debug.getinfo(level, 'S') if not i then break end lines[#lines + 1] = i.linedefined end print(table.concat(lines, ' '))") end
local co = coroutine.create(function() coroutine.yield(1) return 2 end)
local function inner() local _, v = coroutine.resume(co) return v end
function outer()
  local v = inner()
  if state == 1 then levels() end
  return v
end
local function first() local v = outer() levels() return v end
print(first())
print(first())
