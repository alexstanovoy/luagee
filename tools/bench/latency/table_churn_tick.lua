-- Table read/write churn tick: array fills, hash-table key updates, repeated object reads, and table.clear.
local new, clear = require("table.new"), require("table.clear")
local scratch = new(32, 4)
local keys = {}
for i = 1, 64 do
    keys[i] = "k_" .. i
end
local hash = {}
local entity = {
    pos_x = 1.5,
    pos_y = 2.5,
    pos_z = 3.5,
    vel_x = 0.1,
    vel_y = 0.2,
    vel_z = 0.3,
}

local function step(tick, acc)
    local sum = acc
    for j = 1, 32 do
        scratch[j] = tick + j
    end
    scratch.total = scratch[1] + scratch[32]
    sum = (sum + scratch.total) % 1000000007
    clear(scratch)

    for i = 1, 64 do
        local k = keys[i]
        hash[k] = ((hash[k] or 0) + i + tick % 11) % 65521
        sum = (sum + hash[k]) % 1000000007
    end

    local e_sum = 0
    for _ = 1, 64 do
        e_sum = e_sum + entity.pos_x + entity.pos_y + entity.pos_z
        e_sum = e_sum + entity.vel_x + entity.vel_y + entity.vel_z
    end
    return (sum + math.floor(e_sum)) % 1000000007
end

return {
    warmup = 200,
    ticks = 2500,
    step = step,
}
