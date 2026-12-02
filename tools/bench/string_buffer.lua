local buffer = require("string.buffer")
local b = buffer.new(128)
local sum = 0
for i = 1, 150000 do
    b:reset():put("key/"):putf("%04d", i % 10000)
    local value = buffer.decode(buffer.encode({tostring(b), i % 7, true}))
    sum = (sum + #value[1] + string.byte(value[1], 8) + value[2]) % 1000000007
    assert(value[3] == true)
end
print(sum, tostring(b))
