-- Coroutines suspended inside library functions: what those still need is collected by nobody meanwhile.

local function collect() collectgarbage() collectgarbage() end

for turn = 1, 2 do
    local t = setmetatable({}, { __mode = "k" })
    local first, second = { id = 1 }, { id = 2 }
    t[first], t[second] = 10, 20
    local co = coroutine.create(function() table.foreach(t, function(k, v) coroutine.yield(k.id, v) end) return "done" end)
    print(turn, coroutine.resume(co))
    first = turn == 1 and first or nil
    second = nil
    collect()
    local ok = coroutine.resume(co)
    print(ok, coroutine.status(co))
end

local function sum(list, items)
    local total = 0
    local co = coroutine.wrap(function() list(items, function(k, v) coroutine.yield(type(k) == "table" and k[1] or k, v) end) end)
    while true do
        local k, v = co()
        if not k then return total end
        total = total + k * v
        collect()
    end
end
local objects = {}
for i = 1, 6 do objects[{ i }] = i * 100 end
print(sum(table.foreach, objects), sum(table.foreachi, { 5, 6, 7 }))

-- Functions made for one protected call, and a metamethod that is replaced while it waits.
local co = coroutine.wrap(function()
    return pcall(function(t) coroutine.yield("in pcall") return t.text end, { text = "argument" })
end)
print(co()) collect() print(co())
co = coroutine.wrap(function()
    return xpcall(function(t) coroutine.yield("in xpcall") error(t.text) end, function(m) return "handled " .. m end, { text = "argument" })
end)
print(co()) collect() print(co())
local meta = {}
meta.__add = function(a, b) meta.__add = nil coroutine.yield("in __add") return a.n + b.n end
co = coroutine.wrap(function() return setmetatable({ n = 1 }, meta) + setmetatable({ n = 2 }, meta) end)
print(co()) collect() print(co())
meta = { __tostring = function(t) coroutine.yield("in __tostring") return "shown " .. t.n end }
co = coroutine.wrap(function() return tostring(setmetatable({ n = 3 }, meta)) end)
print(co()) collect() print(co())
meta = { __concat = function(a, b) coroutine.yield("in __concat") return (type(a) == "table" and a.n or a) .. (type(b) == "table" and b.n or b) end }
co = coroutine.wrap(function() return "a" .. setmetatable({ n = "b" }, meta) .. setmetatable({ n = "c" }, meta) end)
print(co()) collect() print(co())
