-- Errors: where they say they are, what catches them, and what they leave behind.
print(pcall(error, "x", 0))
local function f() error("lvl2", 2) end
local function g() f() end
print(pcall(g))
local function h() local x = nil; return x.y end
print(xpcall(h, function(m) error("again") end))
local u = newproxy(true)
getmetatable(u).__gc = function() error("in gc") end
u = nil
print(pcall(collectgarbage))
print(coroutine.resume(co))
local co = coroutine.wrap(function() error("in co") end)
print(pcall(co))
local t = setmetatable({}, {__index = function(t, k) return t[k .. "x"] end})
print(pcall(function() return t.a end))
print(pcall(function() local a = {} ; a() end))
print(pcall(function() local a = setmetatable({}, {__call = function(self, x) error("called " .. x) end}); a(5) end))
print(select(2, pcall(error, {code = 1})).code)
print(pcall(function() for i = 1, "x" do end end))

-- A global that is not there, in every place of a loop's head.
local list = {}
print(pcall(function() for i = 1, limit do list[i + 1] = i end end))
print(pcall(function() for i = limit, 5 do list[i + 1] = i end end))
print(pcall(function() for i = 1, 5, limit do list[i + 1] = i end end))
print(pcall(function() for i = 1, {} do list[i + 1] = i print(i .. "x", -i, i < 3) end end))
print(pcall(function() for i = 1, "3" do list[i + 1] = i end return #list end))
print(pcall(function() for k in 5 do end end))
print(pcall(function() for k in nil do end end))
-- Code that is fine as long as it does not run.
local n = 0
for k, v in pairs({}) do assert(k == v or k - missing .. "x" == v); n = n + 1 end
print(n == 0)
for i = 1, 3 do print(pcall(function() nothing.bar() end)) end
print(pcall(function() local t = {f = {}} t.f.g.h = 1 end))
print(pcall(function() local t = {} t[nil] = 1 end), pcall(function() local t = {} t[0 / 0] = 1 end))
print(pcall(function() return #5 end), pcall(function() return -{} end), pcall(function() return {} .. "x" end))
print(pcall(function() return {} < {} end), pcall(function() return 1 < "2" end), pcall(function() return nil > 1 end))
for i = 1, missing_too do print(i) end
