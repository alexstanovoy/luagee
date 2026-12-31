-- Whatever loaded code passes to coroutines is what one of the program's that it can get at was compiled for, and is
-- nothing to those it cannot: nobody has to leave compiled code for it.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end
local function count(n) for _ = 1, 9 do n = n + coroutine.yield(n) end return n end
local own = coroutine.wrap(count)
print(own(1), own(2))

--- values of any type to a wrapped function
local function kinds(...)
  local names = {}
  for i = 1, select("#", ...) do names[i] = type((select(i, ...))) end
  return table.concat(names, " ")
end
echo = coroutine.wrap(function(a) while true do a = coroutine.yield(a, kinds(a)) end end)
print(echo(1), echo(2))
run([[
  print(echo("x")) print(echo(true)) print(echo(false)) print(echo(nil))
  print(select(2, echo({}))) print(select(2, echo(print))) print(select(2, echo(coroutine.create(print))))
]])
print(echo(3), own(3))

--- values of any type to a coroutine
Task = coroutine.create(function(a)
  local seen = {}
  while true do
    seen[#seen + 1] = type(a)
    a = coroutine.yield(table.concat(seen, " "))
  end
end)
print(coroutine.resume(Task, 1))
print(coroutine.resume(Task, 2))
run([[
  for _, given in ipairs({ "x", true, {}, print, 0.5 }) do print(coroutine.resume(Task, given)) end
  print(coroutine.resume(Task)) print(coroutine.status(Task))
]])
print(coroutine.resume(Task, 3), own(3))

--- numbers that the program never passes
sums = coroutine.wrap(function(n) local sum = 0 while true do sum = sum + n n = coroutine.yield(sum, sum % 7, n < 3) end end)
print(sums(1), sums(2))
run([[
  for _, n in ipairs({ 0.5, -3, 2 ^ 40, -2 ^ 53, 1e300, 1 / 3 }) do print(sums(n)) end
  print(sums(1 / 0)) print(sums(-1 / 0))
]])
print(own(3))

--- more values and fewer
local function listed(...) return select("#", ...), ... end
Many = coroutine.create(function(...)
  print("begun", listed(...))
  local a, b = coroutine.yield()
  print("two", a, b)
  while true do print("all", listed(coroutine.yield())) end
end)
coroutine.resume(Many, 1)
coroutine.resume(Many, 1, 2)
coroutine.resume(Many, 1)
run([[
  coroutine.resume(Many) coroutine.resume(Many, nil) coroutine.resume(Many, 1, "b", nil)
  coroutine.resume(Many, unpack({}, 1, 40))
]])
coroutine.resume(Many, 2)
print(own(3))

--- coroutines that only loaded code begins
local function pairing(a, b) while true do a, b = coroutine.yield(b, a) end end
Begun = coroutine.wrap(pairing)
Other = coroutine.create(function(...) local n = select("#", ...) while true do n = n + select("#", coroutine.yield(n)) end end)
function made() return coroutine.wrap(pairing) end
local mine = coroutine.wrap(pairing)
print(mine(1, 2), mine(3, 4))
run([[
  print(Begun("x", 1)) print(Begun()) print(Begun(false, {} ~= nil))
  print(coroutine.resume(Other)) print(coroutine.resume(Other, 1, "b")) print(coroutine.resume(Other, nil))
  local more = made() print(more()) print(more("y")) print(more(1, 2, 3))
]])
print(mine(5, 6), own(3))

--- a function of the program that waits in coroutines of loaded code
function wait(n) local got = coroutine.yield(n) return got end
local function twice(n) return wait(n), wait(n + 1) end
function through(n) return twice(n) end
local inner = coroutine.wrap(function() local sum = 0 for i = 1, 9 do sum = sum + through(i) end return sum end)
print(inner(), inner(2), inner(3))
run([[
  local mine = coroutine.wrap(function() local a = wait("first") local b, c = through(2.5) return a, b, c end)
  print(mine()) print(mine("x")) print(mine({} ~= nil)) print(mine())
]])
print(inner(4), own(3))

--- coroutines of loaded code beside the program's
print(own(3))
run([[
  local mine = coroutine.wrap(function(a) while true do a = coroutine.yield(a .. "!") end end)
  print(mine("x"), mine("y"))
  local co = coroutine.create(function(...) coroutine.yield(...) return "end", {} ~= nil end)
  print(coroutine.resume(co, "a", nil, 0.5)) print(coroutine.resume(co, "b")) print(coroutine.resume(co))
  local function tail(co, ...) return coroutine.resume(co, ...) end
  print(tail(coroutine.create(function(s) return s:rep(2) end), "z"))
]])
print(own(4))

--- protected calls of wrapped functions
guarded = coroutine.wrap(function(a) while true do a = coroutine.yield(a) end end)
print(guarded(1), guarded(2))
run([[
  print(pcall(guarded, "x")) print(xpcall(guarded, print, "y")) print(pcall(pcall, guarded, {} ~= nil))
  local mine = coroutine.wrap(function(a) while a do a = coroutine.yield(a .. "!") end return "end", false end)
  print(pcall(mine, "x")) print(xpcall(mine, print, "y")) print(pcall(pcall, mine)) print(pcall(mine))
]])
print(guarded(3), own(3))

--- waits that the library or a value comes to
Task = coroutine.create(function(a)
  local wait = { coroutine.yield, print }
  while true do
    local _, given = pcall(coroutine.yield, a)
    a = wait[1](given)
    a = string.gsub("a-b", "%w", coroutine.yield) .. tostring(a)
  end
end)
print(coroutine.resume(Task, 1))
for i = 2, 5 do print(coroutine.resume(Task, i)) end
run([[ for i = 1, 9 do print(coroutine.resume(Task, ("x"):rep(i))) end print(coroutine.resume(Task)) ]])
print(own(3))

--- a coroutine that the program gives to loaded code
local given = coroutine.create(function(a) while true do a = coroutine.yield(a) end end)
print(coroutine.resume(given, 1))
run([[ local co = ... print(coroutine.resume(co, "x")) print(coroutine.resume(co)) ]], given)
local held = coroutine.wrap(function(a) while true do a = coroutine.yield(a) end end)
print(held(1))
run([[ local held = ... print(held("x")) print(held()) ]], held)
print(coroutine.resume(given, 2), held(2), own(3))
