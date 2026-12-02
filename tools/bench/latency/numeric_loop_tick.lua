-- Numeric control-flow tick: 2D matrix step + branchy accumulator loop per tick.
local x, y, vx, vy = 11, 29, 3, 7

local function step(tick, acc)
    local s = acc
    local lx, ly, lvx, lvy = x, y, vx, vy
    local base = tick % 13
    for i = 1, 1000 do
        lvx = (3 * lvx + 2 * lvy + i + base) % 1021
        lvy = (lvx + 5 * lvy) % 1021
        lx = (lx + lvx) % 8191
        ly = (ly + lvy) % 8191
        local m = i % 7
        if m < 3 then
            s = (s + lx * 2 + m) % 1000000007
        else
            s = (s + ly - 1) % 1000000007
        end
    end
    x, y, vx, vy = lx, ly, lvx, lvy
    return s
end

return {
    warmup = 200,
    ticks = 3000,
    step = step,
}
