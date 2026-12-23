-- Tables that call each other in a ring: an error where the call is, also when the call is the last thing a function does.
local t = setmetatable({}, {}) getmetatable(t).__call = t
print(pcall(function() return t(1) end))
print(pcall(function() local x = t(1) return x end))
print(pcall(t, 1))
print(pcall(function() for i in t do end end))
print(select(2, pcall(function() t(1) end)))
local u = setmetatable({}, { __call = t })
print(pcall(function() local x = u(1) return x end))
print(pcall(function() local x = u() + 1 return x end))
print(pcall(function() return (u(1)) end))
print(pcall(function() return u(u(1)) end))
print(pcall(table.sort, { 3, 2, 1 }, t))
print(pcall(string.gsub, "abc", "b", t))
print(pcall(function() local a, b = pcall(t) print(a, b) return t() end))
print(pcall(coroutine.wrap(function() local x = t(1) return x end)))
-- The same through a function's results, a method, and a chain that is long but ends.
local ring = { step = u }
print(pcall(function() return ring.step(1) end))
print(pcall(function() return ring:step(1) end))
local function choose(n) if n > 0 then return choose(n - 1) end return u(n) end
print(pcall(choose, 3))
print(pcall(function() local r = choose(3) return r end))
local last = function(...) return select("#", ...) end
for i = 1, 105 do
    last = setmetatable({}, { __call = last })
    if i == 98 or i == 99 or i == 100 or i == 101 then
        print(i, pcall(function() return last(1) end))
        print(i, pcall(function() local n = last(1) return n end))
    end
end
