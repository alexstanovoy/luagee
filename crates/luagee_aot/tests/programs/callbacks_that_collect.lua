-- Library functions that call back: what they still need must outlive a collection in the callback.

local trash = {}
local function collect()
    collectgarbage()
    for i = 1, 50 do trash[i] = function() return "another function" end end
    collectgarbage()
end

local out = {}
local function each(list, items)
    list(items, function(k, v)
        collect()
        out[#out + 1] = tostring(k) .. "=" .. tostring(v)
    end)
end
for _ = 1, 2 do
    each(table.foreach, { a = 1, b = 2, c = 3, d = 4 })
    each(table.foreachi, { 10, 20, 30 })
end
table.sort(out)
print(#out, table.concat(out, ","))
print(table.foreach({ x = { text = "found" } }, function(_, v) collect() return v end).text)
print(table.foreachi({ { text = "first" }, { text = "second" } }, function(_, v) collect() return v end).text)

-- Keys that nothing else holds once the callback took them out of the table.
local t = {}
for i = 1, 5 do t[{ i }] = i end
local sum = 0
print(pcall(table.foreach, t, function(k, v) sum = sum + k[1] * v collect() sum = sum + k[1] end), sum)

-- `gsub` with functions and tables, of strings made for the call.
local function long(i) return ("word" .. i .. " "):rep(20) end
for i = 1, 3 do
    local text = long(i):gsub("%w+", function(word) collect() return "<" .. word .. ">" end)
    print(#text, text:sub(1, 20))
    text = long(i):gsub("(%w)(%w+)", setmetatable({}, { __index = function(_, k) collect() return k:upper() .. "." end }))
    print(#text, text:sub(1, 20))
    local pattern = "%a+" .. i
    text = long(i):gsub(pattern, function(word) collect() return "[" .. word .. "]" end, 2)
    print(#text, text:sub(1, 30))
end
for word in ("some words " .. #trash):gmatch("%a+") do collect() io = io; print(word) end

-- A value shown by a function that collects, among others.
local function shown(name) return setmetatable({}, { __tostring = function() collect() return name .. " shown" end }) end
print(shown("one"), shown("two"), { 1 } ~= nil, shown("three"))
print(("%s, %s and %s"):format(shown("one"), shown("two"), "a constant " .. #trash))
local buffer = require("string.buffer")
print(tostring(buffer.new():put(shown("one"), "text " .. #trash, shown("two"))))
print(tostring(buffer.new():putf("%s %s", shown("one"), "text " .. #trash)))
