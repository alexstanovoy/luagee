-- Compiled and loaded code call each other and work on the same tables, strings, and captured variables.
local function load_source(text) return assert(loadstring(text .. " --" .. tostring(1))) end

shared = { 1, 2, 3, name = "shared" }
function double(x) return x * 2 end
local step = load_source([[
  local t = ...
  t[#t + 1] = double(t[1])
  shared.extra = "new"
  return function(by) t.count = (t.count or 0) + by return t.count, #t end
]])(shared)
print(#shared, shared[4], shared.extra, step(5), step(6))
print(shared.count, rawequal(load_source("return shared")(), shared))

-- A variable that a compiled function captured, changed by loaded code through functions, and the other way around.
local total = 1
function get() return total end
function set(value) total = value end
load_source("set(get() + 41)")()
print(total, get())
local read, write = load_source([[
  local inner = 10
  return function() return inner end, function(value) inner = value end
]])()
write(read() + 1)
print(read(), load_source("return ... + 1")(read()))

-- Functions of either side as callbacks of the library.
local items = { 5, 3, 9, 1 }
table.sort(items, load_source("local a, b = ... return a > b"))
print(table.concat(items, " "))
print((("hello world"):gsub("o", load_source("return '<' .. ... .. '>'"))))
function shout(word) return word:upper() .. "!" end
print(load_source("return (('one two'):gsub('%a+', shout))")())
for i, square in load_source("return function(last, i) if i < last then return i + 1, (i + 1) ^ 2 end end, ..., 0")(3) do
  print(i, square)
end

-- Any number of arguments and results.
function count(...) return select("#", ...), ... end
print(load_source("return count(1, nil, nil)")())
local spread = load_source("local a, b = ... local t = { ..., select('#', ...), ... } return #t, a, b, (...), select('#', (...)), ...")
print(spread())
print(spread(1))
print(spread(1, nil, 3))
print((spread(1, 2)))
local many = {}
for i = 1, 300 do many[i] = i end
local unpacked = load_source("return unpack(..., 1, 300)")
print(select("#", unpacked(many)), (select(300, unpacked(many))))

-- Strings of every length are the same strings.
local names = { [("long key "):rep(20)] = 1, short = 2, [""] = 3 }
print(load_source("local t = ... return t[('long key '):rep(20)], t.short, t['']")(names))
local made = load_source("return { [('long key '):rep(20)] = 4, short = 5 }")()
print(made[("long key "):rep(20)], made.short)

-- A deep call of each through the other.
function even(n) if n == 0 then return true end return odd(n - 1) end
load_source("function odd(n) if n == 0 then return false end return even(n - 1) end")()
print(even(3000), odd(3001))
