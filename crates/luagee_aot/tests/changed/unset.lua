-- The program asks for what it never sets, and loaded code sets it: nothing that is compiled goes by it that nothing is
-- there. Every case is a program of its own, after these lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1), "@mod.lua"))(...) end

--- hooks of a shared table are set one after another
Hooks = {}
local hooks = Hooks
function think(n) if hooks.before then hooks.before(n) end return n + (hooks.extra or 0) end
print(think(1))
run("Hooks.before = function(n) print('before', n) end")
print(think(2))
run("Hooks.extra = 5")
print(think(3))
run("Hooks.before = nil")
print(think(4))

--- a setting with a default gets a value of another kind each time
Config = { name = "main" }
function speed() local mode = Config.mode or "normal" return mode == "fast" and 2 or mode == "normal" and 1 or mode end
print(speed(), Config.name)
run("Config.mode = 'fast'")
print(speed(), Config.name)
run("Config.mode = 7.5")
print(speed(), Config.name)

--- a global that is only asked for is set
function label() return Prefix and Prefix .. "main" or "main" end
print(label())
run("Prefix = 'the '")
print(label())

--- a module's own table gets what the module asks for
local core = { name = "core" }
package.loaded.core = core
function core.update(x)
  if core.mode == "double" then x = x * 2 end
  if core.after then x = core.after(x) end
  return x
end
print(core.update(2))
run("local core = require('core') core.mode = 'double'")
print(core.update(2))
run("local core = require('core') core.after = function(x) return x .. '!' end")
print(core.update(2))

--- a method that no object has is given to one of them and then to all
Unit = {}
Unit.__index = Unit
function Unit.new(health) return setmetatable({ health = health }, Unit) end
function Unit:hit(n)
  self.health = self.health - n
  if self.on_hit then self:on_hit(n) end
  return self.health
end
Units = { Unit.new(10), Unit.new(20) }
print(Units[1]:hit(1), Units[2]:hit(1))
run("Units[1].on_hit = function(self, n) print('one', n) end")
print(Units[1]:hit(1), Units[2]:hit(1))
run("function Unit:on_hit(n) print('all', n, self.health) end")
print(Units[1]:hit(1), Units[2]:hit(1))

--- handlers are found by a name that only a run can tell
Handlers = {}
function fire(event, x) local handler = Handlers[event] return handler and handler(x) or "none" end
print(fire("hit", 1), fire(1, 1), fire(true, 1))
run("Handlers.hit = function(x) return x * 2 end")
run("Handlers[1] = function(x) return x * 3 end Handlers[true] = tostring")
print(fire("hit", 1), fire(1, 1), fire(true, 1))

--- a list that the program only goes through is filled
Queue = {}
function drain() local sum = 0 for i, n in ipairs(Queue) do sum = sum + i * n end return sum, #Queue end
function joined() return table.concat(Queue, " ") end
print(drain())
print(joined())
run("Queue[1] = 5 Queue[2] = 6.5")
print(drain())
print(joined())

--- a table whose pairs are listed gets more of them
Names, Others = { first = 1 }, {}
function count(t) local n = 0 for k, v in pairs(t) do n = n + #tostring(k) + v end return n end
function count_names() local n = 0 for k, v in pairs(Names) do n = n + #k + v end return n end
function count_others() local n = 0 for k, v in pairs(Others) do n = n + #tostring(k) + v end return n end
print(count(Names), count_names(), count_others())
run("Names.second = 2 Others.third = 3 Others[1] = 4")
print(count(Names), count_names(), count_others())

--- a library gets a function the program can do without
function clamp(x) if math.clamp then return math.clamp(x, 0, 5) end return x end
function trim(s) if s.trim then return s:trim() end return s end
print(clamp(9), trim(" a "))
run("function math.clamp(x, low, high) return math.max(low, math.min(x, high)) end")
run("function string.trim(s) return (s:gsub('^%s+', ''):gsub('%s+$', '')) end")
print(clamp(9), trim(" a "))

--- a table that loaded code hands back has got a field on the way
function draw(what) if what.hidden then return "hidden" end return what.text .. (what.tail or "") end
local shown = { text = "a" }
print(draw(shown))
print(run("local shown = ... shown.tail = '!' return draw(shown)", shown))
print(run("return draw({ hidden = true })"))
print(draw(shown))

--- a variable is set by a function that only loaded code calls
local callback, level = nil, 1
function set_callback(f) callback = f end
function set_level(n) level = n end
function fire(x) if callback then return callback(x) * level end return x * level end
print(fire(2))
run("set_callback(function(x) return x * 3 end)")
print(fire(2))
run("set_level(4)")
print(fire(2))

--- a hook is asked for in every round of a loop that sets it
Hooks = {}
function loop(n, set)
  local sum = 0
  for i = 1, n do
    if i == 3 then set() end
    if Hooks.each then sum = sum + Hooks.each(i) end
  end
  return sum
end
print(loop(5, run("return function() Hooks.each = function(i) return i * 10 end end")))
print(loop(5, run("return function() Hooks.each = nil end")))

--- files that seemed to be known are run by a name that loaded code chooses
local function corners(shape) local sum = 0 for _, n in ipairs(shape.corners) do sum = sum + n end return sum end
function show(name)
  if Choose then name = Choose(name) end
  local shape = dofile("shapes/" .. name)
  return shape.name .. " " .. shape.style .. " " .. corners(shape) .. " " .. shape.area(2) .. (shape.note or "")
end
print(show("round"))
run("function Choose(name) return name == 'round' and 'square' or 'round' end")
print(show("round"), show("square"))
