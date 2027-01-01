-- every way a program asks for a position with a protected error
local function at(level) local _, m = pcall(error, "@", level) return m end
local function outer(level) local m = at(level) return m end
for level = 0, 6 do print(level, at(level), (outer(level))) end
local function by_x(level) return select(2, xpcall(function() error("x", level) end, function(m) return m end)) end
for level = 0, 4 do print("x", level, by_x(level)) end
local raise = error
local function alias(level) local ok, m = pcall(raise, "a", level) return m end
print(alias(2), alias(3))
print(select(2, pcall(pcall, error, "p", 2)), select(3, pcall(pcall, error, "p", 3)))
local co = coroutine.wrap(function() return (at(2)), (at(3)), (at(4)) end)
print(co())
print(select(2, pcall(error, { 1 }, 2)) ~= nil, select(2, pcall(error, nil, 2)), select(2, pcall(error, 5, 2)))
