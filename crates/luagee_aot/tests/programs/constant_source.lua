-- Source text that is constant is compiled with the program; what fails to parse or to load fails as it would.
local function dostring (x) return assert(loadstring(x))() end
dostring("x = 'a\0a'")
print(#x)
prog = [=[
print('+')
a1 = [["isto e' um string com várias 'aspas'"]]
print(a1)
]=]
dostring(prog)

prog = [[
a = 1        -- a comment
return debug.getinfo(1).currentline
]]
print(dostring(prog))
local n = 0
local function source(which)
  n = n + 1
  if which == 1 then return "return 1, ..." elseif which == 2 then return "return 2 +" elseif which == 3 then return nil end
  return "local a = ... return a * 2"
end
for i = 1, 4 do
  local ok, f, message = pcall(function() return loadstring(source(i)) end)
  print(i, ok, type(f) == "function" and f(21) or f, message)
end
print(n)
print(pcall(function() local f = rawget(_G, "nothing") or rawget(_G, "loadstring"); return f("return 5")() end))
print(pcall(function() return loadstring(nil) end))
print(pcall(function() return loadstring({}) end))
print(pcall(module), pcall(loadstring), pcall(loadstring, nil))
print(pcall(load, 5 > 4), pcall(dofile, {}), pcall(loadfile, true))
print(loadstring("return 1 +"))
print(loadstring("x =", "=named"))
print(loadstring("x = = 2", "@a/file.lua"))
local add = assert(loadstring("local a, b = ... total = (total or 0) + 1 return a + b, ..."))
print(add(1, 2), add(3, 4), total)
print(loadstring("return ...")(1, nil, 3))
local env = {}
setfenv(add, env)
print(add(5, 6), env.total, total)
for i = 1, 2 do local f = loadstring("local n = 0 return function() n = n + 1 return n end")() print(f(), f()) end
-- Files, once and in a loop.
local f = loadfile("files/one")
print(type(f), f(1), f(2))
for i = 1, 2 do print(i, dofile("files/one")) end
local g = loadfile("files/one")
print(f == g, f ~= nil, count)
print(pcall(function() loadstring(5) end), loadstring(5), select("#", loadstring(5)), select("#", loadstring("")))
print(loadstring(5.5)) print(loadstring(-1)) print(pcall(function() load(true) end))
do
  -- One of these does not parse, and it is the other that runs.
  code = "not lua ="
  print(#code)
  code = "temp = 5"
  assert(loadstring(code))()
  print(temp, type((assert(loadstring(code)))), (select(2, loadstring("return ="))))
end
