-- What the compiler knows of a number's range holds where doubles round, overflow and end.
-- A counter whose step may be of either sign, or not a number.
local function counted(first, last, step)
  local above, below, total = 0, 0, 0
  for i = first, last, step do
    if i > 10 then above = above + 1 end
    if i < -10 then below = below + 1 end
    if total == 50 then break end
    total = total + 1
  end
  return above, below, total
end
print(counted(20, 5, -5))
print(counted(1, 5, 2))
print(counted(-20, -5, 5))
print(counted(12, 5, 0 / 0))
print(counted(1, 5, 0 / 0))
-- Counters that pass the integers doubles hold exactly.
local function far(first, last, step)
  local above, odd, sum = 0, 0, 0
  for i = first, last, step do
    if i >= 4503599627370496 then above = above + 1 end
    if i % 2 == 1 then odd = odd + 1 end
    sum = sum + i % 1009
  end
  return above, odd, sum
end
print(far(0, 1e18, 562949953421312))
print(far(1, 1e18, 562949953421312))
print(far(-1, -1e18, -562949953421312))
for i = 9007199254740991, 9007199254741000, 3 do print(i) end
-- A remainder is computed with a quotient that is rounded, or infinite.
local function rest(a, b)
  local r = a % b
  return r, r >= 0, r < b, 10 - r
end
print(rest(5.3, 0.1))
print(rest(1e100, 3))
print(rest(1e100, 5e-324))
print(rest(-1, 5e-324))
print(rest(9007199254740991, 7))
print(rest(-0.1, 1e300))
print(10 - 1e100 % 5e-324, 2 >= -1 % 5e-324, math.sqrt(5.3 % 0.1) == math.sqrt(5.3 % 0.1))
print(math.fmod(1e100, 5e-324), math.fmod(5.3, 0.1) >= 0)
-- A limit between two integers, for a step of either sign.
local function rounds(first, last, step)
  local n = 0
  for i = first, last, step do n = n + 1 if n > 9 then break end end
  return n
end
print(rounds(2, 1.5, 2), rounds(2, 1.5, -1), rounds(1, 1.5, 2), rounds(1, 1.5, -2), rounds(-3, -1.5, 1))
-- A sum that is no integer beside the largest one.
local function beside(a, b) return b + a - a, b + a end
print(string.format("%.17g %.17g", beside(0.5, 2251799813685247)))
-- A step of zero counts up, one of negative zero or NaN down.
print(rounds(17, 2.25, 0), rounds(1, 2.25, 0), rounds(17, 2, -0), rounds(1, 2, -0), rounds(3, 2, 0 / 0))
local function still(first, last)
  local n = 0
  for i = first, last, 0 do n = n + 1 if n > 4 then break end end
  return n
end
print(still(17, 2), still(2, 17), still(2, 2))
