-- Loaded code gives functions of the program another number of values than the program does itself. Every case is a program
-- of its own, after these lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1), "@mod.lua"))(...) end

--- a global function is given none, fewer and more
function sum(...)
  local all = 0
  for i = 1, select("#", ...) do all = all + (select(i, ...)) end
  return all, select("#", ...)
end
print(sum(1, 2, 3))
print(run("return sum()"))
print(run("return sum(4)"))
print(run("return sum(1, 2, 3, 4, 5, 6, 7, 8, 9, 10)"))
print(sum(4, 5, 6))

--- a function that the program gives none is given values of every kind
function show(...)
  local first, second = ...
  return select("#", ...), type(first), type(second), ...
end
print(show())
print(run("return show(nil)"))
print(run("return show(1.5, 'two', true, nil)"))
print(select("#", run("return show({}, print, nil)")))
print(show())

--- the values are bound, listed and passed on
local M = {}
package.loaded.calls = M
function M.bound(...) local a, b, c = ... return c, b, a end
function M.listed(...) local list = { ... } return #list, table.concat(list, " ") end
function M.after(...) return "after", ... end
function M.on(...) return M.after(...) end
function M.middle(...) return (M.bound(...)), (...) end
print(M.bound(1, 2, 3)) print(M.listed(1, 2, 3)) print(M.on(1, 2, 3)) print(M.middle(1, 2, 3))
run([[
  local M = require("calls")
  for _, name in ipairs({ "bound", "listed", "on", "middle" }) do
    local way = M[name]
    print(name, way())
    print(name, way(1))
    print(name, way(1, 2, 3, 4, 5))
    print(name, way(unpack({ 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 1, 2 })))
  end
]])
print(M.bound(1, 2, 3))

--- a method, a metamethod and a wrapped function are given more
Unit = {}
Unit.__index = Unit
Unit.__call = function(self, ...) return self.name, select("#", ...) end
function Unit:say(text, ...) return self.name .. ": " .. text:format(...) end
unit = setmetatable({ name = "one" }, Unit)
local function wrap(f, ...) local bound = { ... } return function(...) return f(bound[1], ...) end end
wrapped = wrap(unit.say, unit)
print(unit:say("%d", 1), unit(1), wrapped("%d", 2))
print(run("return unit:say('none')"))
print(run("return unit:say('%d %d %d', 1, 2, 3)"))
print(run("return unit()"))
print(run("return unit(1, nil, nil)"))
print(run("return wrapped('%d %d', 3, 4)"))
print(run("return wrapped('none')"))

--- a coroutine of the program is started with more and resumed with none
function body(...)
  local count = select("#", ...)
  while true do count = count + select("#", coroutine.yield(count, ...)) end
end
local own = coroutine.wrap(body)
print(own(1, 2), own(1), own(1))
run([[
  local theirs = coroutine.wrap(body)
  print(theirs())
  print(theirs())
  local more = coroutine.wrap(body)
  print(more(1, 2, 1, 2, 1))
  print(more(2, 1, 2))
]])

--- one that calls itself is given more on its way
function last(n, ...)
  if n == 0 then return ... end
  return last(n - 1, n, ...)
end
print(last(2))
print(run("return last(0)"))
print(run("return last(4, 'end')"))
print(run("return select('#', last(200))"))

--- one that fails and one that is called in protected mode are given another number
function check(...) if select("#", ...) ~= 2 then error("not two: " .. select("#", ...)) end return ... end
print(check(1, 2))
print(run("return pcall(check)"))
print(run("return pcall(check, 1, 2, 3)"))
print(run("return pcall(check, 1, 2)"))
print(run("return xpcall(check, function(text) return 'caught ' .. text end)"))
