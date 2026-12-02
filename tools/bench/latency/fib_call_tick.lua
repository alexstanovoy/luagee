-- Recursive Lua-to-Lua call tick: self-recursive fib per tick.
local function fib(n)
    if n < 2 then
        return n
    end
    return fib(n - 1) + fib(n - 2)
end

local function step(tick, acc)
    local n = 14 + (tick % 3)
    return (acc + fib(n)) % 1000000007
end

return {
    warmup = 200,
    ticks = 2000,
    step = step,
}
