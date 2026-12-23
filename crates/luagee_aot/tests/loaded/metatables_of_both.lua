-- Objects whose methods and operators are on the other side.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end

Vector = {}
Vector.__index = Vector
Vector.__add = function(a, b) return Vector.new(a.v + b.v) end
Vector.__lt = function(a, b) return a.v < b.v end
Vector.__le = function(a, b) return a.v <= b.v end
Vector.__eq = function(a, b) return a.v == b.v end
Vector.__concat = function(a, b) return "joined" end
Vector.__call = function(self, x) return self.v + x end
Vector.__unm = function(self) return Vector.new(-self.v) end
Vector.__tostring = function(self) return "vector " .. self.v end
function Vector.new(v) return setmetatable({ v = v }, Vector) end
function Vector:scaled(by) return Vector.new(self.v * by) end
print(run([[
  local a, b = Vector.new(1), Vector.new(2)
  return (a + b).v, a < b, a > b, a <= b, a == Vector.new(1), a .. "x", "x" .. a .. "y", a(10), (-a).v, tostring(b), b:scaled(4).v
]]))

run([[
  Loaded = { __index = function(t, k) return k .. "?" end, __newindex = function(t, k, v) rawset(t, k, v * 2) end }
  Loaded.__add = function(a, b) return "sum" end
  Loaded.__call = function(self, ...) return select("#", ...), ... end
  Loaded.__lt = function() return true end
  Loaded.__eq = function() return true end
  Loaded.__tostring = function() return "loaded" end
  Loaded.__metatable = "locked"
]])
local o, other = setmetatable({}, Loaded), setmetatable({}, Loaded)
o.x = 21
print(o.x, o.y, o + 1, 1 + o, o < other, o == other, tostring(o), getmetatable(o), o(1, nil))
print(pcall(setmetatable, o, {}))

-- A class each side adds to.
local Shape = {}
Shape.__index = Shape
function Shape:area() return self.w * self.h end
_G.Shape = Shape
local s = setmetatable({ w = 3, h = 4 }, Shape)
print(s:area())
run("function Shape:area() return 'replaced ' .. self.w end function Shape:extra() return 'extra' end")
print(s:area(), s:extra())
print(run("return setmetatable({ w = 5 }, { __index = Shape }):area()"))

-- Errors inside of metamethods.
print(pcall(function() return run("return setmetatable({}, { __add = function() error('no sum') end })") + 1 end))
print(pcall(run, "return Vector.new(1) + 1"))

-- The strings' metatable is one.
run("local strings = getmetatable('') strings.__index.twice = function(s) return s .. s end")
print(("ab"):twice(), run("return ('cd'):twice()"))
getmetatable("").__call = function(s, i) return s:sub(i, i) end
print(run("return ('xyz')(2)"))
