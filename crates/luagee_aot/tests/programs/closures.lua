-- What closures capture: a variable of each round of a loop, shared between functions, and functions that make functions.
function f(x) print("first", x) end
f(1)
pcall(f, 4)
local w
function f(x)
  return function (y)
    return function (z) return x end
  end
end
y = f(10)
w = 1.345
print(y(20)(30))
local h
for i = 1, 3 do local v = i * 10; h = function() return function() return v end end end
print(h()())
local made = {}
for i = 1, 3 do
  local v = i
  local function get() return function() v = v + 1 return v end end
  made[i] = get
end
print(made[1]()(), made[2]()(), made[3]()(), made[1]()())
do
  local function pair() local n = 0 return function() n = n + 1 return n end, function() n = n * 10 return n end end
  local up, tenfold = pair()
  local other = pair()
  print(up(), up(), tenfold(), up(), other())
end
local steps = {}
for i = 1, 4 do
  local before = steps[i - 1]
  steps[i] = function(x) if before then x = before(x) end return x * 2 + i end
end
print(steps[4](1), steps[1](1))
for _, word in ipairs({"a", "b"}) do steps[word] = function() word = word .. word return word end end
print(steps.a(), steps.a(), steps.b())
local i = 1
while i < 4 do local j = i steps[i] = function() j = j + 1 return j end i = i + 1 end
print(steps[1](), steps[1](), steps[3]())
repeat local last = i steps.last = function() return last end i = i - 1 until last < 3
print(steps.last())
