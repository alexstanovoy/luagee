-- Indexing a string fails where `getmetatable("").__index` can't be indexed itself, whether the value is used or not.
local meta, library = getmetatable(""), string
meta.__index = 123
print("number", (pcall(function() local _ = ("hi").field end)), (pcall(function() return ("hi").field end)))
local circle = {}
setmetatable(circle, { __index = circle })
meta.__index = circle
print("circle", (pcall(function() local _ = ("hi").field end)), (pcall(function() return ("hi").field end)))
meta.__index = nil
print("nothing", (pcall(function() local _ = ("hi").field end)), (pcall(function() return ("hi"):upper() end)))
meta.__index = { upper = function(s) return "own " .. library.upper(s) end }
print(("hi"):upper(), (pcall(function() return ("hi"):lower() end)))
for _, value in ipairs({ true, "text" }) do
    meta.__index = value
    print(type(value), (pcall(function() local _ = ("hi").field end)))
end
meta.__index = library
print(("hi"):upper())
