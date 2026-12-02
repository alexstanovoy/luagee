-- Incremental GC churn tick: weak-keyed cache, ephemeron cycles, and userdata finalizers per tick.
local weak = setmetatable({}, { __mode = "k" })
local ring = {}
local finalized = 0
local prototype = newproxy(true)
getmetatable(prototype).__gc = function()
    finalized = finalized + 1
end

local function step(tick, acc)
    local sum = acc
    for i = 1, 32 do
        local key = { i, tick }
        weak[key] = { result = i * (tick % 97 + 1) }
        sum = (sum + weak[key].result) % 1000000007
        if i % 8 == 0 then
            local slot = (tick + i) % 16 + 1
            local old = ring[slot]
            if old and weak[old] then
                weak[old].key = nil
            end
            ring[slot] = key
            weak[key].key = key
        end
        if i % 4 == 0 then
            newproxy(prototype)
        end
    end
    return (sum + finalized) % 1000000007
end

return {
    warmup = 200,
    ticks = 2000,
    step = step,
}
