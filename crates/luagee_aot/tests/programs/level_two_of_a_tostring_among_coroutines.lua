local function pause() coroutine.yield(1) end
local resume = coroutine.wrap(function() pause() pause() end)
resume()
local object = setmetatable({}, { __tostring = function() error("E", 2) end })
local function catch()
    local _, m = pcall(tostring, object)
    return m
end
print(catch())
print(pcall(catch))
