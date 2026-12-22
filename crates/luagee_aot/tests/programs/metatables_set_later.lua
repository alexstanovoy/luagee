-- Objects made before their metatable exists, after it, and of both kinds in one place.
local Complex = {}
local function complex(re, im) return setmetatable({ re = re, im = im }, Complex.meta) end

local early = complex(1, 2)
print(getmetatable(early), pcall(function() return early + early end))
print(pcall(function() return early .. "" end), pcall(function() return -early end), early == complex(1, 2), #early)

function Complex.add(a, b) return complex(a.re + b.re, a.im + b.im) end
function Complex.mul(a, b) return complex(a.re * b.re - a.im * b.im, a.re * b.im + a.im * b.re) end
Complex.meta = {
  __add = Complex.add,
  __mul = Complex.mul,
  __unm = function(a) return complex(-a.re, -a.im) end,
  __eq = function(a, b) return a.re == b.re and a.im == b.im end,
  __lt = function(a, b) return a.re < b.re end,
  __concat = function(a, b) return "(" .. a.re .. "," .. a.im .. ")" .. tostring(b) end,
  __index = { norm = function(a) return a.re * a.re + a.im * a.im end },
}

local function power(z, n)
  local result = complex(1, 0)
  for _ = 1, n do result = result * z + complex(0, 0) end
  return result
end
local z = power(complex(1, 1), 5)
print(z.re, z.im, z .. "!", (-z).re, z == power(complex(1, 1), 5), z < complex(0, 0), z:norm())

for _, o in ipairs({ early, z, complex(3, 4) }) do
  print(pcall(function() return (o + z).re end), pcall(function() return o:norm() end), (pcall(function() return o < z end)))
end
setmetatable(early, Complex.meta)
print((early + z).re, early:norm())

-- A metatable that goes away, and one set by a function that runs later or never.
local box = setmetatable({ n = 1 }, { __add = function(a, b) return a.n + b end })
local function add(x) return box + x end
print(add(1), add(2))
setmetatable(box, nil)
print(pcall(add, 3))
local Late = {}
local function late() return setmetatable({ n = 5 }, Late.meta) end
local function open() Late.meta = { __mul = function(a, b) return a.n * b end } end
local function use() return late() * 2 end
print(pcall(use))
open()
print(pcall(use))

-- Classes listed and written by computed names only in code that sees something else.
local Point = {}
Point.__index = Point
function Point.new(x, y) return setmetatable({ x = x, y = y }, Point) end
function Point:sum() return self.x + self.y end
local settings, copied = { x = "a", y = "b" }, {}
for k, v in pairs(settings) do copied[k] = v end
local which = copied.x == "a" and settings or Point.new(1, 2)
for k in pairs(which) do copied[k .. "2"] = which[k] end
print(copied.x2, copied.y2, Point.new(3, 4):sum(), rawget(Point.new(5, 6), "z"))
