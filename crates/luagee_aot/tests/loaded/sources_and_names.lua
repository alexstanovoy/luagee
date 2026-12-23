-- What `load`, `loadstring`, `loadfile` and `dofile` take, and what they say of anything else.
local suffix = " --" .. tostring(1)

local pieces, i = { "return ", "1", " + ", 41, suffix }, 0
print(load(function() i = i + 1 return pieces[i] end)())
print(load(function() error("broken reader") end))
print(select("#", load(function() error({}) end)), type(select(2, load(function() error({}) end))))
print(load(function() return {} end))
print(load(function() return nil end)())
print(load(function() return "" end)())
local given = false
print(pcall(load(function() given = not given return given and "error('of a reader')" .. suffix or nil end)))
given = false
print(load(function() given = not given return given and "x = = " or nil end, "=named"))
print(coroutine.wrap(function() return load(function() return coroutine.yield() end) end)())

for _, value in ipairs({ 5, false, {}, print }) do
  local fine, message = pcall(loadstring, value)
  print(type(value), fine, type(message) == "function" or message)
end
print(pcall(load))
print(pcall(loadstring))
print(pcall(load, true))
print(pcall(load, "return 1", {}))
print(loadstring("return 1" .. suffix, nil)(), loadstring("return ..." .. suffix, "name")(7, 8))
for _, name in ipairs({ "=name", "@file.lua", "text", "two\nlines", "", ("x"):rep(100), "=" .. ("y"):rep(100), "@" .. ("z"):rep(100) }) do
  print(pcall(loadstring("error('e')" .. suffix, name)))
end
print(loadstring("\27Lua" .. suffix))
print(type(loadstring("#!shebang\nreturn 1" .. suffix)))
print(loadstring("return '\0', #'\0'" .. suffix)())

for _, name in ipairs({ "no_such", "../up", "/etc/passwd", "", "a//b", "a\\b", "nul\0", "\255", ("n"):rep(300) }) do
  local fine, message = pcall(dofile, name)
  print(fine, (message:gsub("%z", "\\0")))
  local none, reason = loadfile(name)
  print(none, (reason:gsub("%z", "\\0")))
  fine, message = pcall(require, name)
  print(fine, (message:gsub("%z", "\\0")))
end
print(loadfile())
print(pcall(dofile))

-- A function loaded twice is two functions, with one text.
local text = "local n = 0 return function() n = n + 1 return n end" .. suffix
local first, second = loadstring(text)(), loadstring(text)()
print(first(), first(), second(), first == second)
local again = loadstring(text)
print(again() == again(), again()())
