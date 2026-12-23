-- `getfenv` and `setfenv` of functions, levels and coroutines of both sides.
local function load_source(text) return assert(loadstring(text .. " --" .. tostring(1))) end

local own = setmetatable({}, { __index = _G })
local chunk = setfenv(load_source("x = 42 return getfenv(1), x"), own)
print(chunk() == own, x, own.x, getfenv(chunk) == own)
local function compiled() return y end
setfenv(compiled, { y = "other" })
print(compiled(), getfenv(compiled).y)
function reads_a_global() return z end
load_source("setfenv(reads_a_global, { z = 'set by loaded code' })")()
print(reads_a_global(), load_source("return getfenv(reads_a_global).z")())

-- What a function makes has its environment.
local maker = setfenv(load_source("v = 'inner' return function() return v end, function(new) v = new end"), setmetatable({}, { __index = _G }))
local get, put = maker()
put("again")
print(get(), v, getfenv(get) == getfenv(maker))

-- Levels through functions of both sides.
local function outer()
  local caller, itself, main = load_source("return getfenv(2), getfenv(1), getfenv(0)")()
  return caller == _G, itself == _G, main == _G
end
print(outer())
local function enclosed()
  load_source("setfenv(2, setmetatable({ mine = 'level 2' }, { __index = _G }))")()
  return mine
end
print(enclosed(), mine)
print(load_source("setfenv(1, ...) return mine")({ mine = "level 1" }))
print(load_source("local function f() return getfenv(2).name end setfenv(1, { getfenv = getfenv, name = 'above' }) return (f())")())
for _, level in ipairs({ 50, -1, 1.5, 0 / 0, 1 / 0, "x", "1", false }) do
  local fine, env = pcall(getfenv, level)
  print(tostring(level), fine, type(env) == "table" and env == _G or env)
end
print(pcall(setfenv, 1, 5))
print(pcall(setfenv, 60, {}))
print(pcall(setfenv, print, {}))

-- The environment of a coroutine is that of the chunks it loads.
local before, new = getfenv(0), setmetatable({ mine = "of the program" }, { __index = _G })
setfenv(0, new)
print(getfenv(0) == new, load_source("return mine")(), getfenv(load_source("return 1")) == new, mine)
local co = coroutine.create(function()
  print(getfenv(0) == new)
  setfenv(0, _G)
  print(getfenv(0) == _G, load_source("return mine")())
end)
print(coroutine.resume(co))
print(getfenv(0) == new)
setfenv(0, before)
print(getfenv(0) == _G)

-- A sandbox that loaded code cannot leave.
local sandbox = { print = print, tostring = tostring }
local caged = setfenv(load_source("leaked = true return print, getfenv, leaked, string"), sandbox)
print(select(2, caged()) == nil, leaked, sandbox.leaked, select(4, caged()))
