local weak = setmetatable({}, {__mode = "k"})
local live = {}
local finalized = 0
local prototype = newproxy(true)
getmetatable(prototype).__gc = function() finalized = finalized + 1 end
local sum = 0
for batch = 1, 500 do
    for i = 1, 256 do
        local key = {i, batch}
        weak[key] = {result = i * batch}
        sum = (sum + weak[key].result) % 1000000007
        if i % 64 == 0 then
            -- The reachable key keeps its ephemeron value (which refers back to it).
            live[i] = key
            weak[key].key = key
        end
        if i % 16 == 0 then newproxy(prototype) end
    end
    for _, key in pairs(live) do
        assert(weak[key].key == key)
        -- Remove the back-reference before dropping the key for Lua 5.1's weak-key GC.
        weak[key].key = nil
    end
end
live = nil
collectgarbage("collect")
collectgarbage("collect")
assert(next(weak) == nil)
print(sum, finalized)
