-- A function as `getmetatable("").__index` runs even where the only method it ever gives is known.
local upper = string.upper
getmetatable("").__index = function(s, k) print("asks", s, k) return upper end
print(("hi"):upper())
local function shout(s) return s:shout() end
print(shout("text"), shout("other"))
local _ = ("unused").field
for i = 1, 2 do print(("round " .. i):loud()) end
