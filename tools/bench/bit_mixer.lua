-- Mix changing 32-bit words with the LuaJIT bit API.
local bit = require("bit")
local xor, rol, rshift, tobit = bit.bxor, bit.rol, bit.rshift, bit.tobit
local a, b = 305419896, 591751049
for i = 1, 2000000 do
    a = xor(rol(tobit(a + b + i), 7), rshift(b, 11))
    b = xor(rol(tobit(b + a), 13), rshift(a, 17))
end
print(bit.tohex(a) .. bit.tohex(b))
