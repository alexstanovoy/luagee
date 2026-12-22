-- A quotient of zeros is not a number, and what is computed from it is not either. LLVM 23.1.0 to 23.1.5 forgets this
-- where it can tell that the divisor itself is a number.
local function average(list)
  local sum = 0
  for i = 1, #list do sum = sum + list[i] end
  return sum / #list * 3 + 5
end
print(average({}), average({ 1, 2 }))
local function rest(n) return 0 % n + 5, 7 - 0 % n end
print(rest(0))
print(rest(3))
local function rests(n, last)
  local sum = 0
  for i = 0, last do sum = sum + i % n end
  return sum
end
print(rests(0, 0), rests(0, 3), rests(3, 5))
local function part(x)
  if x >= 0 then return 0 / x * 3 + 5 end
  return 0 / (x * 0.5) - 1
end
print(part(0), part(2), part(-2))
local function fair(n) return 0 / (n * 0.5) * 3 + 5, -(0 / -n) * 2 end
print(fair(0))
print(fair(4))
-- Every quotient and remainder of numbers that are special.
local function both(a, b) return a / b, a % b, a / b * b + 1 end
local special = { 0, -0, 1, -1, 2.5, 1 / 0, -1 / 0, 0 / 0, 5e-324 }
for _, a in ipairs(special) do
  for _, b in ipairs(special) do print(a, b, both(a, b)) end
end
