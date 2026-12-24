-- Texts of so many bytes, each made in another way; without a way, how many ways there are.
local way, length = ...
if not way then return 7 end
length = tonumber(length)

local encode = require("string.buffer").encode
local function times(count, value)
  if count < 1 then return end
  return value, times(count - 1, value)
end

local function make()
  if way == 1 then return string.char(times(length, 65)) end
  if way == 2 then return utf8.char(times(length / 4, 0x1f600)) end
  if way == 3 then return bit.tohex(1, length) end
  if way == 4 then return ("%q"):format(("\1"):rep((length - 2) / 2)) end
  if way == 5 then return ("%q"):rep(way - 4):format(("\1"):rep((length - 2) / 2)) end
  if way == 6 then return debug.traceback(("x"):rep(length)) end
  return encode({ times((length - 2) / 9, 0.5) })
end
return pcall(make)
