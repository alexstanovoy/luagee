-- What compiled code sees is what loaded code made of it a moment ago.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end

local config = { a = 1, b = { c = 2 } }
Config = config
local function sum() return config.a + config.b.c end
print(sum())
run("Config.a = '10' Config.b = { c = 32 }")
print(sum())
local object = { v = 1 }
Object = object
local function loop()
  local s = 0
  for i = 1, 5 do
    s = s + object.v
    if i == 2 then run("Object.v = 100") end
  end
  return s
end
print(loop())

local list = { 1, 2, 3 }
List = list
for i = 1, 6 do
  if i == 2 then run("table.remove(List, 1) List[10] = 'x'") end
  print(i, list[i], #list)
end
run("setmetatable(List, { __index = function(_, k) return 'index ' .. k end, __newindex = function(t, k, v) rawset(t, k, v * 2) end })")
print(list[50])
list[20] = 21
print(list[20], rawlen and rawlen(list) or #list)
for k in pairs({ a = 1 }) do run("Kept = ...", k) end
print(Kept)

-- Globals, among them the library's.
function global_function(x) return x + 1 end
print(global_function(1))
run("function global_function(x) return 'replaced ' .. x end")
print(global_function(1))
counter = 0
for _ = 1, 3 do run("counter = counter + 1") end
print(counter)
run("_G['made at run time'] = 5 setmetatable(_G, { __index = function(_, k) return 'no ' .. k end })")
print(_G["made at run time"], unknown_global)
run("setmetatable(_G, nil)")
print(unknown_global, rawget(_G, "unknown_global"))
local floor, before = math.floor, print
run("math.floor = function() return 'mine' end string.shout = function(s) return s:upper() .. '!' end")
print(math.floor(1.5), floor(1.5), ("abc"):shout())
run("local real = print print = function(...) real('printed:', ...) end")
print("through the new one")
print = before
print(tostring(nil), type(loadstring), run("return type(print)"))
run("tostring = function() return 'anything' end")
print(tostring(1), 1 .. "")
run("pairs = function(t) return function(_, k) if not k then return 1, t end end end")
for k, v in pairs({ "x" }) do before(k, v[1]) end
run("table.concat, unpack, select = nil")
print(pcall(function() return table.concat({}) end))
print(pcall(function() return select("#") end))
