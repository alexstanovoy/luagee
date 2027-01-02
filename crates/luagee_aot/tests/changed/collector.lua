-- Loaded code lets a program that never could see what the collector took, and when. Every case is a program of its own,
-- after these lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end
list = setmetatable({}, {})
local function garbage() local n = 0 for i = 1, 100 do n = n + #(("x"):rep(8000) .. i) end return n end
local function hold(n) local x = { n } list[1] = x garbage() return list[1] ~= nil end

--- the metatable of a known table gets a mode
print(hold(1))
run("getmetatable(list).__mode = 'v'")
print(hold(2))
collectgarbage()
print(list[1])

--- the metatable of a known table gets a mode under a computed name
print(hold(1))
run("local name = '__' rawset(getmetatable(list), name .. 'mode', 'v')")
print(hold(2))
collectgarbage()
print(list[1])

--- a known table gets a metatable with a mode
print(hold(1))
run("setmetatable(list, { __mode = 'v' })")
print(hold(2))
collectgarbage()
print(list[1])

--- a known table gets a metatable with a mode that was read from text
print(hold(1))
run([[
  local buffer = require("string.buffer")
  setmetatable(list, buffer.decode(buffer.encode({ __mode = "v" })))
]])
print(hold(2))
collectgarbage()
print(list[1])

--- loaded code has the program give a metatable its mode
function put(t, key, value) t[key] = value end
print(hold(1))
run("put(getmetatable(list), '__mode', 'v')")
print(hold(2))
collectgarbage()
print(list[1])

--- a known table gets a metatable that the program gave a mode
function filled(key, value) local t = {} t[key] = value return t end
print(hold(1))
run("setmetatable(list, filled('__mode', 'v'))")
print(hold(2))
collectgarbage()
print(list[1])

--- compiled code gives a metatable of loaded code a mode without knowing the name
notes = {}
local function note(key) notes[key] = "v" end
local function kept(n) local x = { n } rawset(list, 1, x) garbage() return rawget(list, 1) ~= nil end
note(tostring(run("return 'other'")))
print(kept(1))
note(tostring(run("setmetatable(list, notes) return '__mode'")))
print(kept(2))
print(kept(3))
run("return 'any code may run here'")
for i = 1, 500 do local s = ("a"):rep(8000) .. i end
print(rawget(list, 1))
print(kept(4))
collectgarbage()
print(rawget(list, 1))

--- loaded code gives a table the metatable that compiled code gave a mode without knowing the name
notes = {}
local function note(key) notes[key] = "v" end
local function kept(n) local x = { n } rawset(list, 1, x) garbage() return rawget(list, 1) ~= nil end
note(tostring(run("return '__mode'")))
print(kept(1))
run("setmetatable(list, notes)")
print(kept(2))
collectgarbage()
print(rawget(list, 1))

--- the keys of a known table become weak
keys = setmetatable({}, {})
local function count() local n = 0 for _ in pairs(keys) do n = n + 1 end return n end
local function key(n) local x = { n } keys[x] = n garbage() local r = count() return r end
print(key(1))
run("getmetatable(keys).__mode = 'k'")
print(key(2) >= 1)
collectgarbage()
print(count())

--- whatever kind of variable holds the values of a table that became weak
local function parameter(x) list[1] = x garbage() return list[1] ~= nil end
local function unread(n) list[1] = { n } local x = list[1] garbage() return list[1] ~= nil end
local function captured(n) local x = { n } local function get() return x end list[1] = x garbage() return list[1] ~= nil, get end
local function shared(x) return function() list[1] = x garbage() return list[1] ~= nil end end
local function changed(n) local x = { n } list[1] = x garbage() x = 5 return list[1] ~= nil, x end
local function called(n) local x = function() return n end list[1] = x garbage() return list[1] ~= nil end
local function block(n) local r do local x = { n } list[1] = x garbage() r = list[1] ~= nil end return r end
local function all()
  print(parameter({ 1 }), unread(1), (captured(1)), shared({ 1 })(), (changed(1)), called(1), block(1))
end
all()
run("getmetatable(list).__mode = 'v'")
all()

--- a function that only a table which became weak holds is not gone while it runs
local function keep(i, f) list[i] = f return f end
local function made() return function() local n = garbage() return list[1] ~= nil end end
local function all()
  print((keep(1, made())()))
  print((keep(2, function() local n = garbage() return list[2] ~= nil end)()))
end
all()
run("getmetatable(list).__mode = 'v'")
all()

--- while loops make the garbage that a table which became weak is looked through for
local function counting(n)
  local x = { n }
  list[1] = x
  for i = 1, 200 do local s = ("a"):rep(8000) .. i end
  return list[1] ~= nil
end
local function whiling(n)
  local x, i = { n }, 0
  list[1] = x
  while i < 200 do i = i + 1 local s = ("a"):rep(8000) .. i end
  return list[1] ~= nil
end
local function each(n)
  local found = true
  for _, x in ipairs({ { n }, { n } }) do list[1] = x garbage() found = found and list[1] ~= nil end
  return found
end
local function rounds(n)
  local found = true
  for i = 1, 2 do local x = { i } list[i] = x garbage() found = found and list[i] ~= nil end
  return found
end
local function all() print(counting(1), whiling(1), each(1), rounds(1)) end
all()
run("getmetatable(list).__mode = 'v'")
all()

--- a table becomes weak while the function that fills it is under way
local function fill(first)
  if first then run("getmetatable(list).__mode = 'v'") end
  local x = { first }
  list[1] = x
  local n = 0
  for i = 1, 200 do n = n + #(("a"):rep(8000) .. i) end
  return list[1] ~= nil, n
end
print(fill(true))
print(fill(false))

--- a table becomes weak and loses what it can while the functions that filled it are under way
boxes = { {}, {}, {}, {} }
run([[
  function nothing() end
  function weaken(i) setmetatable(boxes[i], { __mode = "v" }) collectgarbage() return boxes[i][1] ~= nil end
]])
local function variable(n) local x = { n } rawset(boxes[1], 1, x) local there = weaken(1) return there end
local function parameter(x) rawset(boxes[2], 1, x) local there = weaken(2) return there end
local function block(n) do local x = { n } rawset(boxes[3], 1, x) nothing() end local there = weaken(3) return there end
local function replaced(n) local x = { n } rawset(boxes[4], 1, x) nothing() x = n local there = weaken(4) return there, x end
local function all() print(parameter({ 2 }), variable(1), block(3), replaced(4)) end
all()

--- a table becomes weak while a function waits that holds what is in it
local function wait(n)
  local x = { n }
  list[1] = x
  coroutine.yield(garbage())
  local found = list[1] ~= nil
  garbage()
  return found, list[1] ~= nil
end
local co = coroutine.wrap(wait)
print(co(1))
run("getmetatable(list).__mode = 'v'")
garbage()
print(co())
co = coroutine.wrap(wait)
print(co(2), co())

--- userdata that variables hold until the same time are finalized in their order
order = {}
run([[
  function proxy(name)
    local p = newproxy(true)
    getmetatable(p).__gc = function() order[#order + 1] = name end
    return p
  end
]])
made = { proxy("older"), proxy("younger") }
local function both()
  local older, younger = made[1], made[2]
  made[1], made[2] = nil, nil
  local n = garbage()
  return n, type(younger)
end
print(both())
collectgarbage()
print(table.concat(order, " "))

--- a userdata lives as long as a variable holds it
gone = 0
run("function proxy() local p = newproxy(true) getmetatable(p).__gc = function() gone = gone + 1 end return p end")
local function parameter(p) local n = garbage() return n end
local function variable() local p = proxy() local n = garbage() return n end
local function counted() return gone end
print(parameter(proxy()), gone)
collectgarbage()
print(gone)
print(variable(), gone)
collectgarbage()
print(gone)

--- a userdata made after a model of loaded code lives as long as a variable holds it
gone = 0
model = newproxy(true)
local function parameter(p) local n = garbage() return n end
print(parameter(newproxy(model)), gone)
collectgarbage()
run("getmetatable(model).__gc = function() gone = gone + 1 end")
print(parameter(newproxy(model)), gone)
collectgarbage()
print(gone)

--- what a variable or an expression held goes with it once a table became weak
run("function nothing() end")
local function lots() for i = 1, 200 do local s = ("a"):rep(8000) .. i end return 1 end
local function small() local n = 0 for i = 1, 3 do local s = ("b"):rep(10) .. i n = n + #s end return n end
local function there() return rawget(list, 1) ~= nil end
local function put(x, n) rawset(list, 1, x) return n end
local function use(x) rawset(list, 1, x) x = nil lots() return there() end
local function third(a, b, c) return c end
local function shapes(k)
  return {
    { "block", function(n) do local x = { k } small() rawset(list, 1, x) end lots() return there() end },
    { "branch", function(n) if n then local x = { k } small() rawset(list, 1, x) end lots() return there() end },
    { "counting", function(n) for i = 1, 2 do local x = { k } small() rawset(list, 1, x) end lots() return there() end },
    { "leaving", function(n) while true do local x = { k } small() rawset(list, 1, x) if n then break end end lots() return there() end },
    { "jumping", function(n) if n then local x = { k } small() rawset(list, 1, x) goto done end ::done:: lots() return there() end },
    { "round", function(n)
      local found
      for i = 1, 3 do lots() found = there() local x = { k } small() rawset(list, 1, x) end
      return found
    end },
    { "round with loaded code", function(n)
      local found
      for i = 1, 3 do nothing() lots() found = there() local x = { k } small() rawset(list, 1, x) end
      return found
    end },
    { "replacing", function(n) local x = { k } small() rawset(list, 1, x) x = n lots() return there(), x end },
    { "closure", function(n) do local x = function() return k end small() rawset(list, 1, x) end lots() return there() end },
    { "statement", function(n) put({ k }, small()) lots() return there() end },
    { "argument", function(n) local found = third(put({ k }, small()), lots(), there()) return found end },
    { "condition", function(n) if not put({ k }, small()) then return 1 elseif lots() then return there() end end },
    { "callee", function(n) local found = use({ k }, small()) return found end },
  }
end
local before = shapes(1)
local function all(shapes) for i = 1, #shapes do print(shapes[i][1], shapes[i][2](i)) end end
all(before)
run("getmetatable(list).__mode = 'v'")
all(before)
all(shapes(2))

--- a table that the program makes weak without knowing it loses what nobody holds while it is filled
notes = {}
local function note(key) notes[key] = "v" end
local function filled(size)
  local n, last = 0
  for i = 1, size do last = { ("x"):rep(1000) .. i } rawset(list, i, last) end
  for i = 1, size do if rawget(list, i) then n = n + 1 end end
  return n, rawget(list, size) == last
end
note(tostring(run("return 'other'")))
print(filled(10))
run("setmetatable(list, notes)")
note(tostring(run("return '__mode'")))
local n, found = filled(4000)
print(n < 3000, found)

--- the same where the function that fills it is the first to run after that
notes = {}
local function note(key) notes[key] = "v" end
local function filled(size)
  local n, last = 0
  for i = 1, size do last = { ("x"):rep(1000) .. i } rawset(list, i, last) end
  for i = 1, size do if rawget(list, i) then n = n + 1 end end
  return n, rawget(list, size) == last
end
note(tostring(run("return 'other'")))
note(tostring(run("setmetatable(list, notes) return '__mode'")))
local n, found = filled(4000)
print(n < 3000, found)

--- what an assignment replaces that nobody reads goes with it once a table became weak
run("function nothing() end")
local function lots() for i = 1, 200 do local s = ("a"):rep(8000) .. i end return 1 end
local function small() local n = 0 for i = 1, 3 do local s = ("b"):rep(10) .. i n = n + #s end return n end
local function there() return rawget(list, 1) ~= nil end
local function shapes(k)
  return {
    { "number", function(n) local x = { k } small() rawset(list, 1, x) x = 5 lots() return there() end },
    { "false", function(n) local x = { k } small() rawset(list, 1, x) x = false lots() return there() end },
    { "text", function(n) local x = { k } small() rawset(list, 1, x) x = "done" lots() return there() end },
    { "sum", function(n) local x = { k } small() rawset(list, 1, x) x = n + 1 lots() return there() end },
    { "variable", function(n) local x = { k } small() rawset(list, 1, x) x = n lots() return there() end },
    { "library", function(n) local x = { k } small() rawset(list, 1, x) x = math.floor lots() return there() end },
    { "twice", function(n) local x = { k } small() rawset(list, 1, x) x = 5 small() x = 6 lots() return there() end },
    { "later", function(n) local x small() x = { k } small() rawset(list, 1, x) x = 5 lots() return there() end },
    { "block", function(n) do local x = { k } small() rawset(list, 1, x) x = 5 lots() return there() end end },
    { "parameter", function(n) n = { k } small() rawset(list, 1, n) n = 5 lots() return there() end },
    { "round", function(n)
      nothing()
      local function round(n)
        if n == 0 then lots() return there() end
        local x = { k }
        small()
        rawset(list, 1, x)
        return round(n - 1)
      end
      local found = round(2)
      return found
    end },
  }
end
local before = shapes(1)
local function all(shapes) for i = 1, #shapes do print(shapes[i][1], shapes[i][2](i)) end end
all(before)
run("getmetatable(list).__mode = 'v'")
all(before)
all(shapes(2))

--- non-self tail calls release caller variables once a table became weak
local function check() collectgarbage() return rawget(list, 1) ~= nil end
local function small() local n = 0 for i = 1, 3 do local s = ("b"):rep(10) .. i n = n + #s end return n end
local function tail_local(k) local x = { k } small() rawset(list, 1, x) return check() end
local function tail_direct(k) local x = { k } rawset(list, 1, x) return check() end
local function tail_param(x) small() rawset(list, 1, x) return check() end
local function nontail_local(k) local x = { k } small() rawset(list, 1, x) return (check()) end
local function tail_self(k)
  local f = function() return check() end
  rawset(list, 1, f)
  return f()
end
local function run_all(k)
  print("local", tail_local(k))
  print("direct", tail_direct(k))
  print("param", tail_param({ k }))
  print("nontail", nontail_local(k))
  print("self", tail_self(k))
end
run_all(1)
run("getmetatable(list).__mode = 'v'")
run_all(2)

--- tail call into loaded code releases caller variables with a static weak table
w = setmetatable({}, { __mode = "v" })
local function run_tail(src)
  local x = {}
  w[1] = x
  return assert(loadstring(src))()
end
print("loaded_tail_static", run_tail("collectgarbage() return w[1] ~= nil --" .. tostring(1)))

--- tail call into loaded code releases caller variables once a table became weak
local function run_tail_dyn(src)
  local x = {}
  rawset(list, 1, x)
  return assert(loadstring(src))()
end
local code = "collectgarbage() return rawget(list, 1) ~= nil --" .. tostring(1)
print("before_weak", run_tail_dyn(code))
run("getmetatable(list).__mode = 'v'")
print("after_weak", run_tail_dyn(code))
