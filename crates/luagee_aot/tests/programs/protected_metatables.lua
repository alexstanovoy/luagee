-- `getmetatable` gives `__metatable` where there is one, of strings and proxies too.
local text_meta = getmetatable("")
text_meta.__metatable = 12345
local proxy = newproxy(true)
getmetatable(proxy).__metatable = 67890
local other = newproxy(proxy)
local m1, m2, m3 = getmetatable("hello"), getmetatable(proxy), getmetatable(other)
print(type(m1), type(m1) == "number", m1 == 12345, m1 + 1)
print(type(m2), type(m2) == "number", m2 == 67890, m2 + 1)
print(type(m3), m3 == m2)
local get = getmetatable
print(get("text"), get(proxy), pcall(get, "text"))
text_meta.__metatable = nil
print(getmetatable("") == text_meta, type(getmetatable("")))
text_meta.__metatable = false
print(getmetatable("") == false, type(getmetatable("")), getmetatable(5), getmetatable(nil))
local open = newproxy(true)
print(type(getmetatable(open)), getmetatable(newproxy()))
local t = setmetatable({}, { __metatable = "locked" })
print(getmetatable(t), type(getmetatable(t)), pcall(setmetatable, t, {}))
