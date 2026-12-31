-- What goes in and out of the program's coroutines gets to loaded code, too, that holds one of them or waits in one.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end

--- a table that a coroutine gave
local kept = { x = 1 }
function gen() return coroutine.wrap(function() coroutine.yield(kept) end) end
local function read() return kept.x + 1 end
print(read())
run("local t = gen()() t.x = '41'")
print(read())
run("local t = gen()() t.x = 'a'")
print(pcall(read))

--- a table that a coroutine gave at its end
local held = { v = 2 }
co = coroutine.create(function() return held end)
local function twice() return held.v * 2 end
print(twice())
run("local _, h = coroutine.resume(co) h.v = nil")
print(pcall(twice))

--- a table that a coroutine failed with
local failed = { w = 3 }
bad = coroutine.wrap(function() error(failed) end)
local function thrice() return failed.w * 3 end
print(thrice())
run("local ok, e = pcall(bad) e.w = 'q'")
print(pcall(thrice))

--- a function and the fields of a table that only a coroutine gives
local function secret(x) return "secret " .. tostring(x) end
local point = { c = 3, a = 1, b = 2 }
co = coroutine.wrap(function() local got = coroutine.yield(secret) local again = coroutine.yield(point) return got, again end)
print(run("local f = co() return f(5)"))
print(run("local p = co('x') local names = {} for k, v in pairs(p) do names[#names + 1] = k .. v end p.a = 'one' p[1] = 'first' return table.concat(names, ' ')"))
print(point.a, point.b, #point, point[1])
print(pcall(co, "y"))

--- a value that loaded code passes to a coroutine
local seen
function body(...) local t = coroutine.yield({ y = 1 }) seen = t return t end
wrapped = coroutine.wrap(function() local a = coroutine.yield() seen = a return a end)
wrapped()
run("wrapped({ z = 'text' })")
print(type(seen), seen.z)
local mine = { n = 1 }
local function total() return mine.n * 2 end
thread = coroutine.create(function() local got = coroutine.yield(mine) return got end)
print(total())
run("local _, m = coroutine.resume(thread) m.n = {}")
print(pcall(total))

--- what the program passes to a coroutine that loaded code waits in
local function inner(n) return n * 2 end
local list = {}
for i = 1, 3 do list[i] = i end
local co = coroutine.create(function() return run("local f = coroutine.yield() local l = coroutine.yield(f(4)) l[2] = 'two' l.x = 1 return #l") end)
print(coroutine.resume(co))
print(coroutine.resume(co, inner))
print(coroutine.resume(co, list))
print(list[1], list[2], list[3], inner(5))
local sum = 0
print(pcall(function() for i = 1, #list do sum = sum + list[i] end end), sum)

--- functions that loaded code only finds among the calls under way
local function add(a, b)
    local f = run("return debug.getinfo(2, 'f').func")
    if a > 10 then return "large" end
    found = f
    return a + b
end
print(add(1, 2))
print(run("local f = found return pcall(f, 'x', 'y')"))
print(run("local f = found return f(20, {}), f(2.5, 1)"))

--- the calls of a coroutine that waited when a function was replaced
function step(n) return n end
local function part(n) coroutine.yield(n) return step(n) + 1 end
local co = coroutine.wrap(function() for i = 1, 3 do local got = part(i) coroutine.yield(got) end return "end" end)
print(co(), co())
run("function step(n) local lines = {} for level = 1, 4 do local i = debug.getinfo(level, 'l') lines[#lines + 1] = i and i.currentline or '-' end print(table.concat(lines, ' ')) return n * 100 end")
print(co(), co(), co(), co(), co())

--- the calls of a coroutine that waits in its own function when a function is replaced
function step(n) return n end
local co = coroutine.wrap(function() local s = 0 while true do s = s + step(1) coroutine.yield(s) end end)
print(co(), co())
run("function step(n) local lines = {} for level = 1, 3 do local i = debug.getinfo(level, 'l') lines[#lines + 1] = i and i.currentline or '-' end print(table.concat(lines, ' ')) return n * 100 end")
print(co(), co())

--- an environment for the caller, set in a coroutine that waited
function step() return where end
where = "outside"
local function part() coroutine.yield() local s = step() return s, where end
local co = coroutine.wrap(function() part() coroutine.yield() return part() end)
co() co() co()
run("local env = setmetatable({ where = 'inside' }, { __index = _G }) function step() setfenv(2, env) return 'set' end")
print(co())

--- a coroutine of loaded code waits in a compiled function that never did
function wait(n) return coroutine.yield(n) end
function outer(n) local v = wait(n) return v * 2 end
print(pcall(outer, 1))
print(pcall(outer, 2))
print(run([[local co = coroutine.wrap(function() return outer(1) end)
  local first = co()
  return first, co(21)]]))

--- a coroutine changes a global before it gives back control
rate = 5
rate = 6
thread = coroutine.create(function() coroutine.yield() end)
local function once() coroutine.resume(thread) return rate * 2 end
print(once())
run("thread = coroutine.create(function() rate = '7' end)")
print(once())

--- a global changes while a compiled loop waits in its coroutine
rate = 5
rate = 6
local function body() local s = 0 for i = 1, 3 do coroutine.yield(s) s = s + rate * 2 end return s end
local function turns() local co = coroutine.wrap(body) co() co() run("rate = '7'") print(pcall(co)) print(pcall(co)) end
local co = coroutine.wrap(body)
print(co(), co(), co())
rate = 6
turns()

--- a value loaded code passes to a coroutine comes out of it to compiled code
local function body() local a = coroutine.yield(0) coroutine.yield(0) return a end
local function last(co) local ok, v = coroutine.resume(co, 2) return v * 2 end
local function made() local co = coroutine.create(body) coroutine.resume(co) return co end
local first = made()
coroutine.resume(first, 1) print(last(first))
local second = made()
run("coroutine.resume((...), '21')", second)
print(last(second))
local third = made()
run("coroutine.resume((...), {})", third)
print(pcall(last, third))

--- which functions are under way in a coroutine that compiled code made
function step()
  assert(loadstring("for level = 1, 5 do local i = debug.getinfo(level, 'Sl') print(level, i and i.linedefined, i and i.currentline) end --" .. tostring(1)))()
end
local function made(n)
  local co = coroutine.create(function(n)
    step()
    return n + coroutine.yield(5)
  end)
  local _, first = coroutine.resume(co, n)
  return first, select(2, coroutine.resume(co, 2))
end
local function wrapped(n)
  local both = coroutine.wrap(function(n)
    local kept = n + 1
    step()
    coroutine.yield(kept)
    step()
    return kept
  end)
  return both(n) + both()
end
print(made(1))
print(wrapped(1))

--- the calls of a coroutine only a branch never taken gives
local function deep() coroutine.yield(1) return 2 end
local co = coroutine.create(function() local v = deep() return v end)
print(coroutine.resume(co))
function give(flag) if flag then return co end return 0 end
print(give(false))
run("local co = give(true) print(debug.traceback(co)) print(coroutine.resume(co))")

--- where a coroutine is that waits in its own function
co = coroutine.create(function()
  local n = 1
  coroutine.yield(n)
  n = n + 1
  coroutine.yield(n)
end)
coroutine.resume(co)
run("print(debug.traceback(co))")
coroutine.resume(co)
run("print(debug.traceback(co))")

--- the caller of a function that ended in making a coroutine
X = "global"
local function pause() coroutine.yield("paused") end
local function body() pause() return "over" end
local function made() return coroutine.create(body) end
local function wrapped() return coroutine.wrap(body) end
local function first()
  local co = made()
  run("setfenv(2, setmetatable({ X = 'other' }, { __index = _G }))")
  return X, co
end
local function second()
  local go = wrapped()
  local caller = run("local i = debug.getinfo(2, 'S') return i.what .. i.linedefined")
  return caller, run("return debug.traceback('here')"), go
end
local x, co = first()
print(x, X, coroutine.resume(co))
print(coroutine.resume(co))
local caller, calls, go = second()
print(caller, go(), go())
print(calls)

--- who asked a function of the program that ends in making a coroutine
local function pause() coroutine.yield("paused") end
local function body(...) if select("#", ...) == 0 then pause() end coroutine.yield("given") end
function made() return coroutine.create(body) end
print(coroutine.resume(made(), 1))
print(run([[
  local co = made()
  print(coroutine.resume(co))
  local function asker() local i = debug.getinfo(2, "S") return i.what, i.linedefined end
  return asker()
]]))

--- the caller of a coroutine whose function ends in a wait
local function body(n) if n == 0 then return n end return coroutine.yield(n) end
local function first()
  local _, n = coroutine.resume(coroutine.create(body), 1)
  local caller = run("local i = debug.getinfo(2, 'S') return i.what .. i.linedefined")
  return n, caller, run("return debug.traceback('here')")
end
print(first())
co = coroutine.create(body)
coroutine.resume(co, 2)
print(run("return debug.traceback(co)"))
print(coroutine.resume(co, 3))

--- a function that ends in a wait is under way until that is over
local function made(n)
  if n == 0 then return n end
  return coroutine.yield(n)
end
co = coroutine.create(function(n) local v = made(n) return v end)
print(coroutine.resume(co, 2))
run("print(debug.traceback(co))")
print(debug.traceback(co))
print(coroutine.resume(co, 3))
co = coroutine.create(run([[
  return function(n)
    if n == 0 then return n end
    return coroutine.yield(n)
  end
]]))
coroutine.resume(co, 2)
print(debug.traceback(co))
print(coroutine.resume(co, 3))

--- a coroutine that loaded code starts with what its function is not compiled for
local function body(f) local n = f() coroutine.yield(n) return n end
local function one() return 1 end
co = coroutine.create(body)
print(run([[
  local function start() return coroutine.resume(co, function() return "text" end) end
  local ok, n = start()
  local i = debug.getinfo(1, "S")
  print(debug.traceback(co))
  return ok, n, i.what
]]))
print(coroutine.resume(co))
local fresh = coroutine.create(body)
print(coroutine.resume(fresh, one))
print(coroutine.resume(fresh))

--- the caller of a coroutine whose function ends in a call of what it is given
X = "global"
local function id(n) return n end
local function body(n, f) if n == 0 then return n end return f(n) end
local function first(f)
  local co = coroutine.create(body)
  print(coroutine.resume(co, 1, f))
  local caller = run("local i = debug.getinfo(2, 'S') return i.what .. i.linedefined")
  print(caller, run("return debug.traceback('here')"))
  run("setfenv(2, setmetatable({ X = 'other' }, { __index = _G }))")
  print(coroutine.resume(co, 2))
  return X
end
print(first(id), X)
print(first(coroutine.yield), X)

--- the same with the function that `wrap` gives
X = "global"
local function id(n) return n end
local function body(n, f) if n == 0 then return n end return f(n) end
local function first(f)
  local go = coroutine.wrap(body)
  local given = go(1, f)
  local caller = run("local i = debug.getinfo(2, 'S') return i.what .. i.linedefined")
  print(given, caller, run("return debug.traceback('here')"))
  run("setfenv(2, setmetatable({ X = 'other' }, { __index = _G }))")
  print(pcall(go, 2))
  return X
end
print(first(id), X)
print(first(coroutine.yield), X)

--- a function that ends in a call of what waits is under way until that is over
local function id(n) return n end
local function last(n, f) if n == 0 then return n end return f(n) end
local function body(n, f) local v = last(n, f) return v end
local waiter = setmetatable({}, { __call = coroutine.yield })
for _, f in ipairs({ id, coroutine.yield, waiter, run("return coroutine.yield") }) do
  co = coroutine.create(last)
  print(select("#", coroutine.resume(co, 1, f)), run("return debug.traceback(co)"))
  print(coroutine.resume(co, 2))
  co = coroutine.create(body)
  print(select("#", coroutine.resume(co, 1, f)), run("return debug.traceback(co)"))
  print(coroutine.resume(co, 2))
end

--- the caller of a coroutine that waits by way of the library or of a handler
run([[
  function who()
    local i, n = debug.getinfo(2, "S"), 2
    while debug.getinfo(n + 1, "l") do n = n + 1 end
    return i.what .. i.linedefined, n
  end
]])
local wait = coroutine.yield
local model = { __index = wait, __newindex = wait, __call = wait, __add = wait, __concat = wait, __lt = wait, __unm = wait }
local object, other = setmetatable({}, model), setmetatable({}, model)
local function message(text) return text end
local function calls() coroutine.resume(coroutine.create(function(n) return pcall(wait, n) end), 1) local at, n = who() return at, n end
local function minds() coroutine.resume(coroutine.create(function(n) return xpcall(wait, message, n) end), 1) local at, n = who() return at, n end
local function walks() coroutine.resume(coroutine.create(function() return table.foreach({ 5 }, wait) end), 1) local at, n = who() return at, n end
local function each() coroutine.resume(coroutine.create(function(n) for x in wait, n do return x end end), 1) local at, n = who() return at, n end
local function reads() coroutine.resume(coroutine.create(function() return object.x end), 1) local at, n = who() return at, n end
local function writes() coroutine.resume(coroutine.create(function(n) object.x = n return n end), 1) local at, n = who() return at, n end
local function called() coroutine.resume(coroutine.create(function(n) return object(n) end), 1) local at, n = who() return at, n end
local function adds() coroutine.resume(coroutine.create(function(n) return object + n end), 1) local at, n = who() return at, n end
local function joins() coroutine.resume(coroutine.create(function(n) return object .. n end), 1) local at, n = who() return at, n end
local function compares() coroutine.resume(coroutine.create(function() return object < other end), 1) local at, n = who() return at, n end
local function negates() coroutine.resume(coroutine.create(function() return -object end), 1) local at, n = who() return at, n end
print(calls())
print(minds())
print(walks())
print(each())
print(reads())
print(writes())
print(called())
print(adds())
print(joins())
print(compares())
print(negates())

--- a function that ends in a call that several handlers lead to a wait is under way until that is over
local function last(n, f) if n == 0 then return n end return f(n) end
local function body(n, f) local v = last(n, f) return v end
local loaded = run("return function(n, f) if n == 0 then return n end return f(n) end")
local function behind(count, f) for i = 1, count do f = setmetatable({}, { __call = f }) end return f end
for _, count in ipairs({ 1, 2, 3, 99, 100 }) do
  local f = behind(count, coroutine.yield)
  for _, ends in ipairs({ last, body, loaded }) do
    co = coroutine.create(ends)
    local ok, first = coroutine.resume(co, 1, f)
    print(count, ok, type(first), run("return debug.traceback(co)"))
    print(coroutine.resume(co, 2))
  end
end

--- the calls of a function that several handlers lead to
X = "global"
run([[
  function who() local i = debug.getinfo(3, "Sl") return i.what .. i.linedefined, i.currentline end
  function give() setfenv(3, setmetatable({ X = "other" }, { __index = _G })) end
]])
local function inner(...)
  local at, line = who()
  print(select("#", ...), at, line, debug.traceback("here"))
  give()
  return 1
end
local function behind(count, f) for i = 1, count do f = setmetatable({}, { __call = f }) end return f end
local function first(f) local n = f(1) return X, n end
local function second(f) local n = f(1) return X, n end
local function third(f) local n = f(1) return X, n end
print(first(inner))
print(second(behind(1, inner)))
print(third(behind(3, inner)))
print(run("local f = ... local n = f(1) return X, n", behind(2, inner)))
print(X)

--- a coroutine of the program that loaded code only finds as it runs in it
run("function visit() found = coroutine.running() end")
local function wait(n) local got = coroutine.yield(n) return got end
local own = coroutine.create(function()
  visit()
  local sum = 0
  while true do sum = sum + (wait(sum) or 100) end
end)
print(coroutine.resume(own))
print(coroutine.resume(own, 2))
run("print(coroutine.resume(found, '7')) print(coroutine.resume(found)) print(coroutine.resume(found, 0.5))")
print(coroutine.resume(own, 5))

--- what a coroutine is given goes through a function that may have been left
run("function visit() found = coroutine.running() end")
local function wait(n) visit() local got = coroutine.yield(n) return got end
local function never(n) return n end
local own = coroutine.create(function()
  local sum = 0
  while true do
    local got = (#tostring(sum) < 9 and wait or never)(sum)
    sum = sum + (type(got) == "table" and 100 or got)
  end
end)
print(coroutine.resume(own))
print(coroutine.resume(own, 2))
print(run("return coroutine.resume(found, {})"))
print(coroutine.resume(own, 4))

--- what a coroutine gives goes through a function that may have been left
local idle = coroutine.create(function() while true do coroutine.yield() end end)
local function step(co, x) coroutine.resume(idle) local _, given = coroutine.resume(co, x) return given end
local function all(...) return ... end
local function once(co, x)
  local _, given = all(pcall(step, co, x))
  return type(given) == "table" and "a table" or given + 1
end
local mine = coroutine.create(function(a) while true do a = coroutine.yield(a * 2) end end)
print(once(mine, 1), once(mine, 2))
local theirs = run("return coroutine.create(function() while true do coroutine.yield({}) end end)")
print(once(theirs, 3), once(theirs, 4))
print(once(mine, 5))

--- a coroutine of loaded code gives compiled code what none of the program's gives
local function step(co, x) local _, given = coroutine.resume(co, x) return given end
local mine = coroutine.create(function(a) while true do a = coroutine.yield(a * 2) end end)
print(step(mine, 1) + 1)
theirs = run("return coroutine.wrap(function(a) while true do a = coroutine.yield(tostring(a)) end end)")
print(pcall(function() return theirs(1) + 1 end))
thread = run("return coroutine.create(function(a) coroutine.yield('8') return {}, 'end' end)")
print(pcall(function() return step(thread, 1) + 1 end))
print(pcall(function() return step(thread, 1) + 1 end))
print(step(mine, 2) + 1)
