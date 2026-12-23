-- What a buffer decodes has the metatables its options list.
local buffer = require("string.buffer")
local meta = { __index = { greet = function(self) return "hello " .. self.name end } }
local other = { __tostring = function(self) return "shown " .. self.n end, __add = function(a, b) return a.n + b.n end }
local object = setmetatable({ name = "world", n = 42 }, meta)
local encoded = buffer.new({ metatable = { meta, other } }):encode(object)
local decoded = buffer.new({ metatable = { meta, other } }):put(encoded):decode()
print(decoded:greet(), decoded.n, getmetatable(decoded) == meta)

local options = { dict = { "name", "n" }, metatable = { other, meta } }
local both = buffer.new(options):encode({ object, setmetatable({ n = 7 }, other), { plain = true } }):get()
local first, second, third = unpack(buffer.new(options):put(both):decode())
print(first:greet(), tostring(second), second + second, getmetatable(third), third.plain)

-- Without the options they are plain tables.
local plain = buffer.decode(buffer.encode(object))
print(plain.name, getmetatable(plain), pcall(function() return plain:greet() end))
local later = {}
later.metatable = { meta }
print(buffer.new(256, later):put(buffer.new(256, later):encode(object)):decode():greet())
