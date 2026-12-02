-- Leaf native call tick: tight LuaJIT bit.* mixer loop per tick.
local bit = require("bit")
local xor, rol, rshift, tobit = bit.bxor, bit.rol, bit.rshift, bit.tobit
local a, b = 305419896, 591751049

local function step(tick, acc)
    local la, lb = a, b
    local base = tick * 3
    for i = 1, 400 do
        la = xor(rol(tobit(la + lb + i + base), 7), rshift(lb, 11))
        lb = xor(rol(tobit(lb + la), 13), rshift(la, 17))
    end
    a, b = la, lb
    return (acc + la + lb) % 1000000007
end

return {
    warmup = 200,
    ticks = 2500,
    step = step,
}
