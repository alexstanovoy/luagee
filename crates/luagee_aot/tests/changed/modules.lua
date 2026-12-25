-- Loaded code changes which modules there are, and what the functions that load give. Every case is a program of its own,
-- after these lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end

--- a module that was not there is given beforehand
local function optional() local ok, m = pcall(require, "extra.fast") if ok then return m.double(4) end return "without" end
print(optional())
run("package.preload['extra.fast'] = function() return { double = function(x) return x .. x end } end")
print(optional())

--- a module that was not there is put among the loaded ones
local function optional() local ok, m = pcall(require, "extra") return ok and m or "without" end
print(optional())
run("package.loaded.extra = 42")
print(optional())

--- a module that was not there is found by a searcher of loaded code
local function optional() local ok, m = pcall(require, "extra") if ok then return m.name end return "without" end
print(optional())
run("table.insert(package.loaders, function(name) return function(...) return { name = name .. select('#', ...) } end end)")
print(optional(), require("another").name)

--- a module takes the place of a library the program has a fallback for
local ok, compat = pcall(require, "compat")
local math = ok and compat.math or math
local function top(a, b) return math.max(a, b) end
print(top(1, 2), ok)
local function again() local found, m = pcall(require, "compat") return (found and m.math or math).max(1, 2) end
print(again())
run("package.preload.compat = function() return { math = { max = function() return 'other' end } } end")
print(again(), top(1, 2))

--- a module that was not there gives nothing
local function optional() local ok, m = pcall(require, "extra") return ok, ok and m end
print((optional()))
run("package.preload.extra = function() end")
print(optional())
run("package.loaded.extra = false")
print(optional())

--- a module that was not there raises a table
local function optional() local ok, m = pcall(require, "extra") return ok, type(m) == "table" and m.code end
print(optional())
run("package.preload.extra = function() error({ code = 7 }) end")
print(optional())

--- a module that was not there changes what the function that asks for it relies on
local limit = 10
Config = { step = 2 }
local function optional()
  local step = Config.step
  local ok = pcall(require, "extra")
  return ok, step + Config.step * limit
end
print(optional())
run("package.preload.extra = function() Config.step = '3' end")
print(optional())
print(optional())

--- a module is asked for by a function that is called protected
local function get() return require("extra").value end
local function optional() local ok, value = pcall(get) return ok, ok and value end
print(optional())
run("package.preload.extra = function() return { value = 'there' } end")
print(optional())

--- a module is asked for under xpcall
local function optional() local ok, m = xpcall(require, function() return "handled" end, "extra") return ok and m.value or m end
print(optional())
run("package.preload.extra = function() return { value = 'there' } end")
print(optional())

--- the search for a module that is not there raises something else
local function optional() local ok, m = pcall(require, "extra") return ok, type(m) end
print(optional())
run("table.insert(package.loaders, 1, function() error({}) end)")
print(optional())

--- require itself is replaced where a module is optional
local function optional() local ok, m = pcall(require, "extra") return ok, ok and m end
print((optional()))
run("require = function(name) return name .. ' made up' end")
print(optional())

--- modules whose names are made of known parts
package.preload["kind.one"] = function() return { value = 1 } end
package.preload["kind.two"] = function() return { value = 2 } end
local function sum() local s = 0 for _, name in ipairs({ "one", "two" }) do s = s + require("kind." .. name).value end return s end
print(sum())
run("package.loaded['kind.two'] = { value = 2.5 }")
print(sum())
run("package.loaded['kind.one'] = nil package.preload['kind.one'] = function() return { value = '40' } end")
print(sum())

--- fields whose names are made of known parts
local t = { left_x = 1, left_y = 2, right_x = 3, right_y = 4 }
local function sum(t) local s = 0 for _, side in ipairs({ "left", "right" }) do for _, axis in ipairs({ "x", "y" }) do s = s + t[side .. "_" .. axis] end end return s end
print(sum(t))
run("local t = ... t.right_y = '40' t.left_x = 0.5", t)
print(sum(t))
run("local t = ... t.left_y = nil", t)
print(pcall(sum, t))

--- a name that grows with every round
local seen = {}
local function grow(n) local name = "" for i = 1, n do name = name .. "a" seen[name] = i end return seen.aaa, seen[("a"):rep(n)] end
print(grow(5), grow(20))
run("(...).aaa = 'changed'", seen)
print(seen.aaa, grow(2))

--- what loadstring gives is not called by the function that loads
local function load(text) local f, message = loadstring(text) return type(f), message end
print(load("return 1 --" .. tostring(1)))
print(load("return return --" .. tostring(1)))
run("loadstring = function(text) return { text = text }, 5 end")
local f, message = loadstring("x")
print(type(f), message, load("y"))

--- what loadstring gives is kept and called later
local kept = {}
local function keep(name, text) kept[name] = loadstring(text .. " --" .. tostring(1)) return kept[name] ~= nil end
local function call(name, x) return kept[name](x) end
print(keep("double", "return (...) * 2"), call("double", 4))
print(keep("broken", "return return"), pcall(call, "broken", 4))
print(keep("setter", "limit = ... return limit"), call("setter", "5"), limit)

--- what loaded code raises stays where it is caught
local caught = 0
local function try(f) local ok, message = pcall(f) if not ok then caught = caught + 1 end return ok, type(message) end
local function twice() return caught * 2 end
print(try(function() error("one", 0) end), twice())
print(try(loadstring("error({}) --" .. tostring(1))), twice())
print(try(loadstring("return nil --" .. tostring(1))), twice())

--- what loaded code raises goes through a function that catches nothing
local function through(f) return f() + 1 end
local function outer(f) local ok, message = pcall(through, f) return ok, type(message) == "table" and message.code or message end
print(outer(function() return 1 end))
print(outer(loadstring("error({ code = 'c' }) --" .. tostring(1))))
print(outer(loadstring("return {} --" .. tostring(1))))

--- an error object of the program and one of loaded code are caught at one place
local Failure = {} Failure.__index = Failure
function Failure.text(e) return "failure " .. e.reason end
local function fail(reason) error(setmetatable({ reason = reason }, Failure)) end
local function try(f, ...) local ok, e = pcall(f, ...) if ok then return "fine" end return type(e) == "table" and e:text() or e end
print(try(fail, "own"))
run("local try = ... print(try(function() error({ text = function() return 5 end }) end))", try)
print(try(fail, "again"))

--- options of collectgarbage that collect nothing, while a finalizer waits
local total = 1
run("Held = newproxy(true) local set = ... getmetatable(Held).__gc = function() set('late') end", function(value) total = value end)
local function options()
  Held = nil
  collectgarbage("stop")
  local kind = type(collectgarbage("count"))
  collectgarbage("setpause", 200) collectgarbage("setstepmul", 200)
  collectgarbage("restart")
  return kind, total + 1
end
print(options())
collectgarbage()
print(total)

--- a finalizer of loaded code runs at every option that collects
Total = 1
local function read(option) local before = Total collectgarbage(option) return before ~= nil, Total end
local function leave(value) run("local held = newproxy(true) getmetatable(held).__gc = function() Total = " .. value .. " end") end
print(read("collect"))
leave("'by collect'")
print(read("collect"))
leave("'by step'")
print(read("step"))
leave("'by none'")
print(read())
print(pcall(read, "no such option"))

--- what loadstring gives gets a table of the program as its globals
local env = { print = print, pairs = pairs, limit = 1 }
function env.next_limit(n) return n + env.limit end
local function names() local all = {} for name in pairs(env) do all[#all + 1] = name end return table.concat(all, " ") end
print(env.next_limit(1), names())
local f = setfenv(loadstring("limit = '5' extra = { print = 1 } print(next_limit('2')) --" .. tostring(1)), env)
print(env.next_limit(1))
f()
print(env.next_limit(1), names(), limit)

--- a module the program set to false is asked for by loaded code
local function is_false() return package.loaded.again == false end
package.preload.again = function() return { while_it_runs = is_false() } end
package.loaded.again = false
print(is_false())
run("made = require('again')")
print(made.while_it_runs, is_false())

--- a module the program set to false is asked for by loaded code after another change
other = 1
local function is_false() return package.loaded.again == false end
package.preload.again = function() return { while_it_runs = is_false() } end
package.loaded.again = false
print(is_false(), other)
run("other = 'x'")
run("made = require('again')")
print(made.while_it_runs, is_false(), other)
