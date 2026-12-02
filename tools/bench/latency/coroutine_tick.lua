-- Coroutine yield/resume pingpong tick callback.
local resume, yield = coroutine.resume, coroutine.yield

local function player(x)
    while true do
        x = yield((x * 3 + 7) % 65521)
    end
end

local a = coroutine.create(player)
local b = coroutine.create(player)

local function exchange(co, x)
    local ok, value = resume(co, x)
    assert(ok, value)
    return value
end

local state_x = 5

local function step(tick, acc)
    local x = state_x + (tick % 7)
    local sum = acc
    for _ = 1, 40 do
        x = exchange(a, x)
        x = exchange(b, x)
        sum = (sum + x) % 1000000007
    end
    state_x = x
    return sum
end

return {
    warmup = 200,
    ticks = 2500,
    step = step,
}
