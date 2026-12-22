-- Userdata made by newproxy: their metamethods, calls, use as weak keys, and finalizers.
local u = newproxy(true)
getmetatable(u).__newindex = function (u,k,v) getmetatable(u)[k] = v end
getmetatable(u).__index = function (u,k) return getmetatable(u)[k] end
for i=1,10 do u[i] = i end
for i=1,10 do assert(u[i] == i) end
u.name = "x"
print(u.name, u[3])
local log = {}
local p = newproxy(true)
getmetatable(p).__newindex = log
p.x = 7
print(log.x, pcall(function() local q = newproxy(); q.x = 1 end))
do
local held = {}
local u = newproxy(true)
local s = 0
local a = {[u] = 0}; setmetatable(a, {__mode = 'vk'})
for i=1,10 do held[i] = newproxy(u); a[held[i]] = i end
for k in pairs(a) do assert(getmetatable(k) == getmetatable(u)) end
local a1 = {}; for k,v in pairs(a) do a1[k] = v end
for k,v in pairs(a1) do a[v] = k end
for i =1,10 do assert(a[i]) end held = nil
getmetatable(u).a = a1
getmetatable(u).u = u
do
  local u = u
  getmetatable(u).__gc = function (o)
    s=s+1
  end
end
a1, u = nil
print(next(a) ~= nil)
collectgarbage()
print(s)
collectgarbage()
print(next(a) == nil)
end
local called = newproxy(true)
getmetatable(called).__call = function(self, a, b) return self == called, a, b end
print(called(1, 2)); print((called()))
local inner = setmetatable({}, {__call = function(self, outer, ...) return "inner", select("#", ...), ... end})
local outer = setmetatable({}, {__call = inner}); print(outer(1, 2, 3)); print(pcall(outer, "x"))
print(type(called), pcall(function() return called + 1 end))
print(pcall(function() return called < called end))
getmetatable(called).__lt = function() return true end
getmetatable(called).__eq = function() return true end
print(called < called, called == newproxy(called), called == newproxy(true))
-- Dead ones make room for new ones, with their own metatables and finalizers.
do
  local ended = 0
  local kept = {}
  for i = 1, 5000 do
    local p = newproxy(true)
    local meta = getmetatable(p)
    meta.__index = {number = i}
    meta.__gc = function(self) ended = ended + 1 assert(self.number == i) end
    if i % 100 == 0 then kept[#kept + 1] = p end
    if i % 500 == 0 then p = nil collectgarbage() end
  end
  local sum = 0
  for _, p in ipairs(kept) do sum = sum + p.number end
  print(#kept, sum, ended)
  kept = nil collectgarbage() collectgarbage()
  print(ended)
end
-- A place that holds a table or a userdata: a write goes to the metamethod of the one, and into the other.
do
  local p = newproxy(true)
  getmetatable(p).__newindex = function(u, k, v) print("set", type(u), k, v) end
  getmetatable(p).__index = function(u, k) return k .. "!" end
  local function set(o, k) o.x = 1 o[k] = 2 return rawequal(o, p) or o.x + o[k] end
  local function get(o, k) return o.x, o[k] end
  for _, o in ipairs({ {}, p, newproxy(true), 5 }) do print(pcall(set, o, "y")) print(pcall(get, o, "y")) end
  local changed, seen = 0, {}
  getmetatable(p).__newindex = function() changed = changed + 1 end
  for i = 1, 4 do
    local o = i % 2 == 0 and p or seen
    o.field = i
    seen[i] = changed
  end
  print(changed, table.concat(seen, " "), seen.field)
end
