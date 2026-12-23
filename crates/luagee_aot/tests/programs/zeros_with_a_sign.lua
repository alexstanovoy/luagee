-- 0 and -0 are equal, but not the same.
local function f(x)
    if x == 0 then return 1 / x, tostring(x), -x == 0, 1 / -x end
    return 0, "not zero"
end
print(f(-0.0)) print(f(0)) print(f(5))
local function unequal(x) if x ~= 0 then return "not zero" end return 1 / x end
print(unequal(-0.0), unequal(0), unequal(1))
local zero = 0
local negative = -zero
local function against(x, y) if x == y then return 1 / x, 1 / y end return x, y end
print(against(negative, 0)) print(against(0, negative)) print(against(negative, negative))
local t = { v = negative }
if t.v == 0 then print(1 / t.v, t.v) end
if 0 == t.v then print(1 / t.v, t.v) end
while t.v == 0 do print(1 / t.v) break end
local n = negative
repeat if n == 0 then print(1 / n) end n = n + 1 until n == 2
for _, x in ipairs({ negative, 0, 1 }) do print(x == 0 and 1 / x, x == -0 and x, x == 1 and x) end
print(math.max(negative, 0) == 0 and 1 / math.abs(negative), 1 / (negative * 1), 1 / (negative + 0))
