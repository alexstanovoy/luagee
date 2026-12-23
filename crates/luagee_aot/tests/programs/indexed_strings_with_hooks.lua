-- `getmetatable("").__index` may be a function, which runs at each method of a string.
local log = {}
local meta, library = getmetatable(""), string
local upper = string.upper
meta.__index = function(s, k) print("asks", s, k) if k == "upper" then return upper end end
print(("hi"):upper())
local function shout(s) return s:upper() end
print(shout("a"), shout("b"))
meta.__index = function(s, k) log[#log + 1] = tostring(s) .. "." .. tostring(k) return library[k] end
print(("hi"):upper(), ("abc"):len(), ("x"):rep(3))
local s = "text"
print(s:sub(1, 2), s.missing, s[1])
local _ = ("unused").field
for word in ("one two"):gmatch("%a+") do print(word) end
for i = 1, 2 do local _ = s:byte(i) end
print((s):find("x"), ("%d"):format(3))
print(table.concat(log, " "))
log = {}
meta.__index = setmetatable({}, { __index = function(_, k) log[#log + 1] = k return library[k] end })
print(("hi"):upper(), s:len(), s.other)
for word in ("three"):gmatch("%a+") do print(word) end
print(table.concat(log, " "))
meta.__index = library
print(("hi"):upper(), #log)
