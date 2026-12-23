-- Loaded functions, what they hold, and what holds them are collected as anything else.
local function load_source(text) return assert(loadstring(text .. " --" .. tostring(1))) end

local weak = setmetatable({}, { __mode = "v" })
do
  weak[1] = load_source("return 1")
  weak[2] = load_source("return function() end")()
  local captured = {}
  weak[3] = captured
  weak[4] = load_source("local c = ... return function() return c end")(captured)
end
local kept = load_source("local c = ... return function() return c end")({ "still here" })
collectgarbage()
collectgarbage()
print(weak[1], weak[2], weak[3], weak[4], kept()[1])

-- The code of a function outlives its chunk, as long as any function of it is there.
local inner = load_source([[
  local text = "a constant that is long enough to be an object of its own"
  local function second() return text, "another constant that is long enough to be an object" end
  return function() return second end
]])()
for i = 1, 200 do load_source("local t = { " .. i .. " } return function() return t end")() end
collectgarbage()
print(inner()())

load_source([[
  Weak = setmetatable({}, { __mode = "k" })
  Weak[{}] = 1
  local dies = newproxy(true)
  getmetatable(dies).__gc = function() Done = "finalized by loaded code" end
  dies = nil
  collectgarbage()
  collectgarbage()
]])()
print(next(Weak), Done)
local dies = newproxy(true)
getmetatable(dies).__gc = load_source("Done = 'finalized for compiled code'")
dies = nil
collectgarbage()
collectgarbage()
print(Done)

-- A million bytes of source, a little at a time: all but the last is garbage.
local text = "local a, b, c = 1, 2, 3 return function() return a, b, c end " .. ("-"):rep(2) .. (" "):rep(1000)
for i = 1, 1000 do last = loadstring(text .. i)() end
collectgarbage()
print(collectgarbage("count") < 1000, last())
