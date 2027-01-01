local LONG = ("a message longer than sixteen bytes "):rep(4)
local function bad() local t = nil t.x = 1 end
local function raise(l) error(LONG, l) end
for l = 0, 9 do
  print(l, xpcall(bad, function() local r = string.gsub("a", "a", function() raise(l) end) return r end))
  print(l, xpcall(bad, function() return setmetatable({}, { __index = function() raise(l) end }).x end))
  print(l, xpcall(bad, function() local _, m = pcall(raise, l) return m end))
  print(l, xpcall(bad, function() local _, m = pcall(raise, l) error(m, l) end))
  print(l, xpcall(bad, function() local r = coroutine.wrap(raise)(l) return r end))
  print(l, xpcall(bad, function() return coroutine.wrap(raise)(l) end))
  print(l, xpcall(bad, function() local _, m = coroutine.resume(coroutine.create(raise), l) return m end))
  print(l, xpcall(bad, function() local _, m = xpcall(bad, function() raise(l) end) return m end))
  print(l, xpcall(bad, function() local _, m = xpcall(bad, function() local _, m = pcall(raise, l) return m end) return m end))
  print(l, xpcall(bad, function() local _, m = pcall(error, LONG, l) return m end))
  print(l, pcall(function() local _, m = xpcall(bad, function() raise(l) end) raise(l) end))
end
