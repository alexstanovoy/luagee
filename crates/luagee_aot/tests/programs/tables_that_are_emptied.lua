-- What empties a table or takes its metatable away is a change like any other: nothing that was there is taken for granted.
local clear = require("table.clear")
local M = {}
function M.f(x) return x + 1 end
M.value = 5
M.list = { 1, 2 }
local function use() return M.f and M.f(1), M.value, M.list and #M.list end
print(use())
clear(M)
print(pcall(use))
print(pcall(function() return M.f(1) end))
print(pcall(function() return M.value + 1 end))
M.f = function(x) return x - 1 end
print(pcall(use))
local N = { g = function() return "g" end, n = 1 }
print(N.g(), N.n)
for k in pairs(N) do N[k] = nil end
print(pcall(function() return N.g() end), N.n)
local P = {}
P.h = function() return "h" end
print(P.h())
rawset(P, "h", nil)
print(pcall(function() return P.h() end))
local Q = setmetatable({}, { __index = { z = 9 } })
print(Q.z)
clear(getmetatable(Q))
print(Q.z)
clear(getmetatable(Q).__index or {})
local mt = { __add = function() return "sum" end }
local R = setmetatable({}, mt)
print(R + 1)
mt.__add = nil
print(pcall(function() return R + 1 end))
local mt2 = { __call = function() return "called" end }
local S = setmetatable({}, mt2)
print(S())
clear(mt2)
print(pcall(function() return S() end))

-- The same for tables that are made over and over, and for fields made after the function that clears.
local function fresh() return { a = 1, call = function() return "call" end } end
local function wipe(t) clear(t) return t end
local one = fresh()
print(one.a, one.call(), wipe(one).a, pcall(function() return one.call() end))
one.a = 2
print(one.a, fresh().a, fresh().call())
local late = {}
local function clear_late() clear(late) end
late.x = function() return "x" end
print(late.x())
clear_late()
print(pcall(function() return late.x() end))
local lib = {}
for k, v in pairs(string) do lib[k] = v end
clear(string)
print(string.len, ("x").len, lib.len("abc"), pcall(function() return ("abc"):len() end))
