-- Alternate two method implementations, mutating a closed-over value and adding through a metatable.
local sum = 0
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
local a = setmetatable({value = 11}, {__index = {step = method(1)}, __add = add})
local b = setmetatable({value = 23}, {__index = {step = method(3)}, __add = add})
local objects = {a, b}
for i = 1, 1000000 do
    local obj = objects[1 + i % 2]
    obj.value = obj:step(i % 31) % 8191
    sum = (sum + (a + b)) % 1000000007
end
print(sum, a.value, b.value)
