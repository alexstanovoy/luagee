-- Which table a function's globals are in: changed for a level, a function, a coroutine, and read back.
local G, print, setfenv, getfenv, pcall, setmetatable = _G, print, setfenv, getfenv, pcall, setmetatable
setfenv(1, {G = G})
y = 5
setfenv(1, G)
function three() return 10, 11, 12 end
a = {}
a.x, b, a[1] = 1, 2, three()
print(a.x, b, a[1], y)
do
  local function squares()
    local ten = 10
    local mt = setmetatable({}, {__index = function() getfenv().math = {abs = function(n) return n * n end} return 2 end})
    local _ = mt.x
    print(math.abs(ten))
  end
  local kept = math
  squares()
  math = kept
end
local function own() local me = setfenv(1, {x = 5}) return me, x end
local me, x = own()
print(me == own, x, getfenv(own).x)
print(pcall(function() setfenv(1, nil) end))
print(pcall(function() setfenv(1, 5) end))
print(setfenv(1, G) ~= nil, z)
z = 3
print(z, G.z)
-- The caller's.
local function outer_globals() local e = getfenv(2) return e end
local inside = setmetatable({name = "inside"}, {__index = G})
local function caller() local e = outer_globals() return e, name end
print(outer_globals() == G, (caller()) == G, select(2, caller()))
setfenv(caller, inside)
print((caller()) == inside, select(2, caller()))
local function give(env) setfenv(2, env) end
local function taker(env) give(env) return name end
print(taker(inside), getfenv(taker) == inside, taker({name = "another"}), getfenv(1) == G)
local function twice() local function deeper() return getfenv(2).name end local v = deeper() return v end
setfenv(twice, inside)
print(twice())
-- A coroutine's functions have their own.
local routine = coroutine.wrap(setfenv(function() coroutine.yield(name) name = "changed" coroutine.yield(name) end, inside))
print(routine(), routine(), inside.name, G.name)
print(getfenv(print) == G, pcall(setfenv, print, {}))
