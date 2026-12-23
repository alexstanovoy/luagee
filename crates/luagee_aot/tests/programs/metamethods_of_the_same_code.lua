-- `==`, `<` and `<=` between two tables ask whether their metamethods are the same function, not whether these do the same.
local function make(name, result) return function() print(name) return result end end
local function plain(name) return function(a, b) print(name) return a.n == b.n end end
local first = { __eq = plain("eq"), __lt = plain("lt"), __le = plain("le") }
local second = { __eq = plain("eq"), __lt = plain("lt"), __le = plain("le") }
local shared = { __eq = first.__eq, __lt = first.__lt, __le = first.__le }
local a, b, c, d = setmetatable({ n = 1 }, first), setmetatable({ n = 1 }, second), setmetatable({ n = 1 }, shared), setmetatable({ n = 1 }, first)
print(rawequal(first.__eq, second.__eq), rawequal(first.__eq, shared.__eq))
print(a == b, a ~= b, a == c, a ~= c, a == d, a == a)
print(pcall(function() return a < b end)) print(pcall(function() return a <= b end)) print(pcall(function() return a > b end))
print(a < c, a <= c, a > d, a >= d)

local function without() return function(x, y) print("called") return true end end
local one, two = { __eq = without(), __lt = without() }, { __eq = without(), __lt = without() }
local x, y = setmetatable({}, one), setmetatable({}, two)
print(x == y, x ~= y, select("#", pcall(function() return x < y end)))
print((pcall(function() return x < y end)), x < x)

local held = {}
for i = 1, 2 do held[i] = setmetatable({}, { __eq = make("held " .. i, true), __le = make("order " .. i, true) }) end
print(held[1] == held[2], pcall(function() return held[1] <= held[2] end))
local function object() return setmetatable({}, { __eq = function() return true end }) end
print(object() == object())
local sorted = { x, y, x }
print(pcall(table.sort, sorted))
