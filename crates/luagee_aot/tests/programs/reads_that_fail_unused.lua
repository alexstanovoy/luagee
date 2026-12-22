-- A read that fails does so although nobody uses what it gives, and one that is never reached does not.
local circle = setmetatable({}, {})
getmetatable(circle).__index = circle
print(pcall(function() local unused = circle.x end))
print(pcall(function() return circle.x end))
print(pcall(function() for i = 1, 3 do local unused = circle.x end end))
print(pcall(function() for i = 1, #circle do local unused = circle.x end return "no rounds" end))
circle.x = 5
print(pcall(function() local unused = circle.x return circle.x end))

local chain = { last = "found" }
for i = 1, 90 do chain = setmetatable({}, { __index = chain }) end
print(pcall(function() local unused = chain.first return chain.last end))
for i = 1, 90 do chain = setmetatable({}, { __index = chain }) end
print(pcall(function() local unused = chain.first end))

local Base = {}
Base.__index = Base
local Derived = setmetatable({ name = "derived" }, Base)
Derived.__index = Derived
local object = setmetatable({}, Derived)
print(pcall(function() local unused = object.missing return object.name end))

-- The globals' own metatable is asked for a global that is not there, used or not.
setmetatable(_G, { __index = function(_, name) print("asked for " .. name) return name end })
local function use() local unused = nowhere end
use()
print(elsewhere)
for i = 1, 2 do local unused = again end
setmetatable(_G, getmetatable(circle))
rawset(getmetatable(circle), "__index", _G)
print(pcall(function() local unused = nobody end))
