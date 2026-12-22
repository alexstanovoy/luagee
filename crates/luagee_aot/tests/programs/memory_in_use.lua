-- How much memory is in use is a number of its own, but it is never none, grows with what is kept, and falls after it.
print(collectgarbage("count") > 0)
collectgarbage()
print(collectgarbage("count") > 0)
local before = collectgarbage("count")
local kept = {}
for i = 1, 1000 do kept[i] = { i } end
local more = collectgarbage("count")
print(more > before, #kept)
kept = nil
collectgarbage()
print(collectgarbage("count") < more, collectgarbage("count") > 0)
-- What a variable held is free once that is nil, in a function too that goes on using others.
local function use()
  local large, other = {}, { "other" }
  for i = 1, 1000 do large[i] = { i } end
  collectgarbage()
  local full = collectgarbage("count")
  print(#large, #other)
  large = nil
  collectgarbage()
  local rest = collectgarbage("count")
  print(rest < full / 2, #other)
end
use()
