-- Polymorphic method dispatch, closure upvalue mutation, and metatable __add per tick.
local function method(delta)
    local calls = 0
    return function(self, n)
        calls = calls + delta
        return self.value + n + calls % 17
    end
end

local function add(left, right)
    return left.value + right.value
end

local a = setmetatable({ value = 11 }, { __index = { step = method(1) }, __add = add })
local b = setmetatable({ value = 23 }, { __index = { step = method(3) }, __add = add })
local objects = { a, b }

local function step(tick, acc)
    local sum = acc
    for i = 1, 200 do
        local obj = objects[1 + (i + tick) % 2]
        obj.value = obj:step((i + tick) % 31) % 8191
        sum = (sum + (a + b)) % 1000000007
    end
    return sum
end

return {
    warmup = 200,
    ticks = 2500,
    step = step,
}
