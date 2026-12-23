-- A loop that copies fields, but changes the key or the value first.
local from = { a = 1, b = 2 }
local to = {}
for k, v in pairs(from) do
    if k == "a" then v = "mutated" end
    to[k] = v
end
print(type(to.a), to.a, type(to.a) == "string", type(to.b) == "number")

local renamed = {}
for k, v in pairs(from) do
    if k == "a" then k = "c" end
    renamed[k] = v
end
print(renamed.a, renamed.b, renamed.c)

local emptied = {}
for k, v in pairs(from) do
    if k == "b" then v = nil end
    emptied[k] = v
end
print(emptied.a, emptied.b, emptied.b == nil)

local wrapped = {}
for k, v in pairs({ x = 1, y = "text", z = true }) do
    v = { v }
    wrapped[k] = v
end
print(type(wrapped.x), wrapped.x[1], wrapped.y[1], wrapped.z[1])

local by_call = {}
for k, v in pairs(from) do
    local function change() v = tostring(v) .. "!" end
    if k == "b" then change() end
    by_call[k] = v
end
print(by_call.a, by_call.b, type(by_call.b))
local function copy(source)
    local target = {}
    for k, v in pairs(source) do target[k] = v end
    return target
end
local plain, texts = copy(from), copy({ a = "one", c = "three" })
print(plain.a, plain.b, plain.c, texts.a, texts.b, texts.c)
for k, v in next, from do
    if v == 2 then v = false end
    to[k] = v
end
print(to.a, to.b, type(to.b))
