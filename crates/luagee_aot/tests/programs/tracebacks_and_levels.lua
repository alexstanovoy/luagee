-- The calls under way, as `debug.traceback` and `debug.getinfo` tell them.
print(debug.traceback("top"))
local function lines(text) return (text:gsub("\n%s*%[C%][^\n]*", "")) end
local function inner(x) local t = debug.traceback("inner", 1); return t end
local function outer(x) local r = inner(x); return r end
print(lines(outer(1)))
local t = {}
function t.method(n) if n == 0 then local s = debug.traceback() return s end local s = t.method(n - 1) return s end
print(lines(t.method(3)))
print(lines(t.method(30)))
function t:colon() local s = debug.traceback("colon", 1) return s end
print(lines(t:colon()))
local mt = setmetatable({}, {__add = function(a, b) local s = debug.traceback("add") return s end,
  __index = function(t, k) local s = debug.traceback("index " .. k) return s end, __call = function(self, v) local s = debug.traceback("call") return s end})
print(lines(mt + 1))
print(lines(mt.field))
print(lines(mt(5)))
local function tail() return debug.traceback("tail") end
print(lines(tail()))
local function viatail() return outer(2) end
print(lines(viatail()))
print(lines(select(2, xpcall(function() local x = nil; x.y = 1 end, debug.traceback))))
print(lines(select(2, xpcall(function() outer(1); error("again") end, function(m) local s = debug.traceback(m, 2) return s end))))
print(lines(select(2, xpcall(function() error({}) end, function(m) local s = debug.traceback("table", 1) return s end))))
table.sort({2, 1}, function(a, b) if t then print(lines(debug.traceback("sort"))) t = nil end return a < b end)
print((string.gsub("x", "x", function(c) return (lines(debug.traceback("gsub"))) end)))
local co = coroutine.create(function(a) local function deep() coroutine.yield(1) error("in co") end deep() end)
print(coroutine.resume(co))
print(lines(debug.traceback(co)))
print(lines(debug.traceback(co, "msg", 1)))
print(coroutine.resume(co))
print(pcall(function() error("caught") end))
print(lines(debug.traceback("after")))
for i, v in (function(s, i) if i < 1 then print(lines(debug.traceback("iter"))) return i + 1, i end end), nil, 0 do end
local info = debug.getinfo(1)
print(info.currentline, info.short_src, info.what, info.linedefined)
local function who() local i = debug.getinfo(2) return i.currentline, i.func ~= nil, i.what end
local a, b, c = who()
print(a, b, c)
print(debug.getinfo(0).what, debug.getinfo(50), debug.getinfo(-1), pcall(debug.getinfo))
local function level(n) local i = debug.getinfo(n) return i and i.linedefined end
print(level(1), level(2), level(3))

-- A coroutine shows its own calls: not those of a dead one whose place it has, and none once it ended or failed.
local function pause(value) coroutine.yield(value) end
local function dive(value) pause(value) return value end
for i = 1, 3 do coroutine.resume(coroutine.create(function(value) dive(value) end), i) end
collectgarbage()
print(debug.traceback(coroutine.create(dive)))
local suspended = coroutine.create(function(value) dive(value) end)
coroutine.resume(suspended, 1)
print(debug.traceback(suspended, "suspended"))
coroutine.resume(suspended)
print(coroutine.status(suspended), debug.traceback(suspended))
local failed = coroutine.create(function() dive() error("failed") end)
coroutine.resume(failed)
print(coroutine.resume(failed))
print(coroutine.status(failed), debug.traceback(failed, "failed"))
