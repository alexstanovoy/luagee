-- `getfenv` takes a function or a level, and nothing else.
local get = getfenv
local function shown(ok, message) return ok, type(message) == "string" and (message:gsub("^.-:%d+: ", "")) or type(message) end
print(shown(pcall(get, "bad")))
print(shown(pcall(get, {})))
print(shown(pcall(get, true)))
print(shown(pcall(get, "x1")))
print(shown(pcall(get, newproxy())))
print(shown(pcall(get, coroutine.create(print))))
print(shown(pcall(get, "-1")))
print(shown(pcall(get, print)))
print(get() == _G, get(1) == _G, get(0) == _G, get(print) == _G, get(function() end) == _G)
