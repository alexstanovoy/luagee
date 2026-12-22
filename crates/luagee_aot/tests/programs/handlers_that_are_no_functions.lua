-- What stands for a metamethod and is no function is an error when it is called for, and only then.
local function try(name, f, ...) print(name, pcall(f, ...)) end
local M = {
  __eq = 10, __lt = "text", __le = true, __add = 10, __mod = {}, __concat = {}, __unm = 5, __call = 10, __index = 10,
  __newindex = true, __tostring = 10,
}
local a, b, c = setmetatable({}, M), setmetatable({}, M), {}
try("equal", function() return a == b end)
try("not equal", function() return a ~= b end)
try("not compared", function() return a == a, a == c, a == 1, a ~= nil end)
try("a condition", function() if a == b then return "same" end return "other" end)
try("a loop", function() local n = 0 while a ~= b do n = n + 1 if n > 2 then break end end return n end)
try("not used", function() local _ = a == b end)
try("less", function() return a < b end)
try("not more", function() return a <= b end)
try("sum", function() return a + 1 end)
try("rest", function() return 1 % a end)
try("text", function() return a .. "x" end)
try("minus", function() return -a end)
try("call", function() return a(1) end)
try("read", function() return a.x end)
try("read by a key", function(k) return a[k] end, "x")
try("write", function() a.x = 1 end)
try("write by a key", function(k) a[k] = 1 end, "x")
try("tostring", function() return tostring(a) end)
try("raw", function() return rawequal(a, b), rawget(a, "x"), #a end)

-- The same for those that come later, from a function, or are tables that can be called.
local N = {}
local x, y = setmetatable({}, N), setmetatable({}, N)
local function equal(p, q) return p == q end
try("none", equal, x, y)
N.__eq = 1
try("a number", equal, x, y)
N.__eq = setmetatable({}, { __call = function(_, p, q) return p ~= nil and q ~= nil end })
try("a table that is called", equal, x, y)
N.__eq = setmetatable({}, { __call = 5 })
try("a table that is not", equal, x, y)
N.__eq = false
try("false", equal, x, y)
N.__eq = nil
try("none again", equal, x, y)
local proxy, other = newproxy(true), newproxy(true)
getmetatable(proxy).__eq, getmetatable(other).__eq = 7, 7
try("userdata", function() return proxy == other end)
