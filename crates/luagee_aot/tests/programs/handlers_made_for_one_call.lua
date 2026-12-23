-- The handler of `xpcall`, the function and its arguments may be held by nothing but the call, which may collect.

local trash = {}
local function collect()
    collectgarbage()
    for i = 1, 60 do trash[i] = function() return i end end
    collectgarbage()
end
local function handler(tag) return function(message) return tag .. ": " .. tostring(message) end end
local function fails() collect() error("raised") end
local function fails_with(t) collect() error({ text = t.text }) end

for i = 1, 4 do
    print(i, xpcall(fails, handler("handler " .. i)))
    local ok, message = xpcall(fails, handler("again " .. i))
    print(ok, message)
    local _, shown = xpcall(function() collect() local none = nil; return none.field end, handler("made here " .. i))
    print(shown)
end

-- Through a value, and with arguments nothing else holds.
local protected = { xpcall }
for i = 1, 3 do
    print(protected[1](fails, handler("by value " .. i)))
    local ok, raised = pcall(fails_with, { text = "argument " .. i })
    print(ok, raised.text)
    ok, raised = xpcall(fails_with, function(e) collect() return "table with " .. e.text end, { text = "argument " .. i })
    print(ok, raised)
end

-- In a coroutine that waits inside of the call.
for i = 1, 3 do
    local co = coroutine.wrap(function()
        return xpcall(function() coroutine.yield("waits") error("after waiting") end, handler("suspended " .. i))
    end)
    local waits = co()
    collect()
    print(waits, co())
end
