-- Globals reached as fields of `_G`, by `rawget`, through other names and environments: one place each.
X = 20; print(_G.X, getfenv().X, rawget(_G, "X")); _G.X = 21; print(X); getfenv(0).X = 22; print(X); rawset(_G, "X", 23); print(X)
local g = _G; g.Y = 1; print(Y, g.Y); Y = 2; print(g.Y)
local env = setmetatable({}, {__index = _G}); setfenv(function() print(X, Y, Z) end, env)()
local function pick(c) return c and _G or {X = "other"} end; print(pick(true).X, pick(false).X); pick(true).X = 5; print(X)
local a = setmetatable({}, {__index = function() getfenv().math = {abs = function(n) return n * n end} return 2 end}); local b = a.x; print(math.abs(10))
print(type(package.loaders), package.loaders == package.loaders)
string.extra = function() return "extra" end; print(("x"):extra(), string.extra()); table.mine = 3; print(table.mine)
