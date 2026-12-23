-- The globals may be a metatable as well: a global `__index` set later counts from then on.
local t = setmetatable({}, _G)
print("before", t.foo, pcall(function() return t + 1 end))
__index = function(_, k) return "index of " .. tostring(k) end
print("after", t.foo, t[1])
__add = function() return "sum" end
print(t + 1, 1 + t)
_G["__" .. "concat"] = function() return "joined" end
print(pcall(function() return t .. "x" end))
print(pcall(function() return #t, -t end))
rawset(_G, "__unm", function() return "negative" end)
print(-t)
_G.__call = function(_, x) return "called", x end
print(t(5))
for _, name in ipairs({ "__lt", "__le", "__eq" }) do _G[name] = function() return true end end
local u = setmetatable({}, _G)
print(t < u, t <= u, t == u, t ~= u)
__index, __add = nil, nil
print("again", t.foo, (pcall(function() return t + 1 end)))
__newindex = function(_, k, v) rawset(t, k, tostring(v) .. " kept") end
t.key = 5
print(rawget(t, "key"))
