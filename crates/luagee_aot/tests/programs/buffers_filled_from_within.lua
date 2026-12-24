-- A `__tostring` that a buffer calls while it is given something may put more into that buffer, or take it away. What
-- the buffer holds is counted once.
local new = require("string.buffer").new
local long = ("x"):rep(200000)

local buffer = new()
local more = setmetatable({}, { __tostring = function() buffer:put(long, long) return "<more>" end })
local less = setmetatable({}, { __tostring = function() buffer:reset() return "<less>" end })
local read = setmetatable({}, { __tostring = function() return "<" .. #buffer:get(5) .. ">" end })
local fails = setmetatable({}, { __tostring = function() buffer:put("kept") error("no text") end })
buffer:put("start ", more, " end")
print(#buffer, buffer:get(8), (buffer:tostring():sub(-10)))
buffer:put(less, "after")
print(#buffer, buffer)
buffer:put(" ", read, read)
print(#buffer, buffer)
print(pcall(buffer.put, buffer, "a", fails, "b"))
print(#buffer, buffer)

collectgarbage()
local before = collectgarbage("count")
local kept = {}
for i = 1, 20 do
  buffer = new()
  buffer:put("start", more, more)
  kept[i] = buffer
end
local counted = collectgarbage("count")
collectgarbage()
local held = collectgarbage("count")
print(#kept, counted < held * 1.1, held - before > 20 * 700)

-- A string that a format is given may be long, and so may what it makes of it.
local f = ("%s|"):rep(2)
print(#new():putf(f, long, long), #new():putf("%q", long), #f:format(long, 1))
