-- Loaded code changes tables that compiled code relies on. Every case is a program of its own, after these lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end

--- a field gets another type
local point = { x = 1, y = 2 }
local function length() return point.x * point.x + point.y * point.y end
print(length())
run("(...).x = '3'", point)
print(length())
run("(...).y = {}", point)
print(pcall(length))

--- a field is removed
local point = { x = 1, y = 2 }
local function sum() return point.x + point.y end
print(sum())
run("(...).y = nil", point)
print(pcall(sum))
print(point.x, point.y)

--- a field static code asks for in vain appears
local item = { name = "stone" }
local function describe() if item.weight then return item.name .. " of " .. item.weight end return item.name end
print(describe())
run("(...).weight = 5", item)
print(describe())

--- one of many tables of a class is changed
local function new(v) return { value = v, next = false } end
local a, b = new(1), new(2)
a.next = b
local function total(node) local s = 0 while node do s = s + node.value node = node.next end return s end
print(total(a))
run("(...).value = 2.5", b)
print(total(a))
run("(...).next = { value = 10, next = { value = 'x' } }", b)
print(pcall(total, a))

--- a table made by loaded code takes the place of a known one
local config = { size = { width = 2, height = 3 } }
Config = config
local function area() return config.size.width * config.size.height end
print(area())
run("Config.size = { height = 5, width = 4, depth = 6 }")
print(area())
run("Config.size = { width = '7', height = 2 }")
print(area())
run("Config.size = nil")
print(pcall(area))

--- a table of one class is put where one of another is known
local cat, dog = { sound = "meow", lives = 9 }, { sound = "woof", owner = "somebody" }
Pets = { first = cat, second = dog }
local function talk() return Pets.first.sound .. Pets.first.lives .. " " .. Pets.second.sound .. Pets.second.owner end
print(talk())
run("Pets.first, Pets.second = Pets.second, Pets.first")
print(pcall(talk))
run("Pets.first.lives, Pets.second.owner = 1, 'nobody'")
print(talk())

--- items get other types
local list = { 1, 2, 3 }
local function sum() local s = 0 for i = 1, #list do s = s + list[i] end return s end
print(sum())
run("(...)[2] = 2.5", list) print(sum())
run("(...)[2] = '20'", list) print(sum())
run("(...)[2] = {}", list) print(pcall(sum))

--- items are inserted and removed and moved
local list = { 1, 2, 3 }
local function all() local s = "" for i = 1, #list do s = s .. list[i] .. " " end return s end
print(all())
run("table.insert(..., 4) table.insert(..., 1, 0)", list) print(all())
run("table.remove(..., 2)", list) print(all())
run("table.insert(..., 'word')", list) print(all())
run("for i = 1, 100 do (...)[i] = nil end", list) print(all(), #list)

--- a gap is made in a list
local list = {}
for i = 1, 10 do list[i] = i end
local function sum() local s = 0 for i = 1, 10 do s = s + (list[i] or 0) end return s end
print(sum())
run("(...)[5] = nil", list) print(sum(), list[5])
run("(...)[1000000] = 7", list) print(sum(), list[1000000])

--- a list gets keys of every kind
local list = { "a", "b" }
local function use() local n = 0 for k, v in pairs(list) do n = n + 1 end return #list, n, list[1] end
print(use())
run("local t = ... t.x = 1 t[1.5] = 2 t[true] = 3 t[t] = 4 t[-1] = 5", list) print(use())

--- a list is sorted by loaded code while it is read
local list = { 3, 1, 2 }
local function first_two() local a = list[1] run("table.sort(...)", list) return a, list[1], list[2] end
print(first_two())

--- a table is changed while compiled code lists it
local t = { a = 1, b = 2, c = 3 }
local function walk()
  local n, s = 0, 0
  for k, v in pairs(t) do n = n + 1 s = s + v if n == 1 then run("local t, k = ... for other in pairs(t) do if other ~= k then t[other] = nil end end", t, k) end end
  return n
end
print(walk())

--- values change while compiled code lists a table
local t = { 1, 2, 3 }
local function walk()
  local s = {}
  for i, v in ipairs(t) do s[#s + 1] = tostring(v) if i == 1 then run("(...)[2] = 'two' (...)[3] = nil", t) end end
  return table.concat(s, " ")
end
print(walk())

--- a set of names is listed by static code and grows
local set = { red = 1, green = 2 }
local function names() local l = {} for k in pairs(set) do l[#l + 1] = tostring(k) end table.sort(l) return table.concat(l, " ") end
print(names())
run("(...).blue = 3 (...)[7] = 4", set) print(names())
run("(...).red = nil", set) print(names())

--- a table is listed by loaded code
local object = { b = 2, a = 1 }
object.c = 3
local function sum() return object.a + object.b + object.c end
print(sum())
print(run("local l = {} for k, v in pairs(...) do l[#l + 1] = k .. '=' .. v end table.sort(l) return table.concat(l, ' ')", object))
object.b = nil
print(run("local l = {} for k, v in pairs(...) do l[#l + 1] = k .. '=' .. v end table.sort(l) return table.concat(l, ' ')", object))
print(run("return next({}), next(...) ~= nil", object))

--- a table with fields at fixed places is cleared while it is listed
local object = { a = 1, b = 2, c = 3 }
local function left() return object.a, object.b, object.c end
print(left())
run("for k in pairs(...) do (...)[k] = nil end", object)
print(left())
print(run("return next(...)", object))

--- a fixed field is written under a key made at run time
local object = { alpha = 1, beta = 2 }
local function read() return object.alpha + object.beta end
print(read())
run("(...)['al' .. 'pha'] = 10 rawset(..., 'be' .. 'ta', 20)", object) print(read())
print(run("return (...)['al' .. 'pha'], rawget(..., 'beta'), rawget(..., 'gamma')", object))

--- objects of both sides meet in one list
local list = {}
local function add(v) list[#list + 1] = { v = v, twice = function(self) return self.v * 2 end } end
local function total() local s = 0 for i = 1, #list do s = s + list[i]:twice() end return s end
add(1) add(2)
print(total())
run("local l = ... l[#l + 1] = { v = 10, twice = function(self) return self.v * 200 end }", list)
print(total())
add(3)
print(total())

--- loaded code keeps tables of a class and changes them much later
local kept = {}
local function make(i) local t = { id = i, tag = "t" .. i } run("Kept = Kept or {} Kept[#Kept + 1] = ...", t) return t end
for i = 1, 3 do kept[i] = make(i) end
local function ids() local s = 0 for i = 1, 3 do s = s + kept[i].id end return s end
print(ids())
run("Kept[2].id = 'two' Kept[3].tag = nil")
print(pcall(ids))
print(kept[1].tag, kept[2].id, kept[3].tag)

--- a large constructor's table is changed
local data = { 10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120, 130, 140, 150, 160, 170, 180, name = "tens", unit = "none", first = 10, last = 180 }
local function sum() local s = 0 for i = 1, #data do s = s + data[i] end return s + data.first + data.last end
print(sum(), data.name)
run("local t = ... t[18] = nil t.last = 0.5 t.name = 7", data)
print(sum(), data.name)

--- library functions of loaded code write into known tables
local a, b = { 1, 2, 3 }, { 4, 5, 6 }
local function sum() local s = 0 for i = 1, 3 do s = s + a[i] + b[i] end return s end
print(sum())
run("local a, b = ... if table.move then table.move(a, 1, 2, 2, b) else b[2], b[3] = a[1], a[2] end", a, b) print(sum())
run("local a, b = ... table.sort(b, function(x, y) return x > y end)", a, b) print(sum(), b[1])
run("local a, b = ... b[1] = 'x' table.sort(a, function(x, y) return x > y end)", a, b) print(pcall(sum))

--- a table that holds itself is given away
local loop = { depth = 1 }
loop.me = loop
local function deep() return loop.me.me.me.depth end
print(deep())
run("local t = ... t.me = { me = { me = { depth = 'other' } } }", loop)
print(deep())

--- weak keys appear on a table compiled code fills
local cache = {}
local function fill(n) for i = 1, n do cache[i] = { i } end local c = 0 for i = 1, n do if cache[i] then c = c + 1 end end return c end
print(fill(5))
run("setmetatable(..., { __mode = 'v' })", cache)
collectgarbage() collectgarbage()
print(cache[1], cache[5])

--- a table only a branch the program never took gives is listed, copied and written down
local secret = { a = 1, b = 2 }
function give(flag) if flag then return secret end return 0 end
print(give(false))
run([[
  local t, names = give(true), {}
  for k, v in pairs(t) do names[#names + 1] = k .. "=" .. v end
  print(table.concat(names, " "), next(t), #t)
  local copy = require("table.clone")(t)
  print(copy.a, copy.b)
  local buffer = require("string.buffer")
  local again = buffer.decode(buffer.encode(t))
  print(again.a, again.b)
]])

--- a table of a function that was only found at its level is listed
local function both(phase)
  if phase == 1 then
    assert(loadstring("found = debug.getinfo(2, 'f').func --" .. tostring(1)))()
  else
    return { alpha = 10, beta = 20 }
  end
end
both(1)
local made = both(2)
print(made.alpha, made.beta)
run([[
  local names = {}
  for k, v in pairs(found(2)) do names[#names + 1] = k .. "=" .. v end
  print(table.concat(names, " "))
]])

--- a table with gaps from a branch never taken has the length it always had
local gaps = {}
gaps[5] = 100
function give(flag) if flag then return gaps end return 0 end
print(give(false), gaps[5])
run([[
  local t, names = give(true), {}
  for k, v in pairs(t) do names[#names + 1] = k .. "=" .. v end
  print(#t, table.concat(names, " "))
  t[1] = 1 t[2] = 2
  print(#t)
]])

--- a table made in a branch never taken is listed
function give(flag) if flag then return { one = 1, two = { three = 3 } } end return 0 end
print(give(false))
run("for k, v in pairs(give(true)) do print(k, type(v)) if type(v) == 'table' then print(next(v)) end end")

--- items under keys past what an integer holds exactly, by table.insert
list = { 10, 20 }
function scan()
  local keys, sum = {}, 0
  for k, v in pairs(list) do keys[#keys + 1] = tostring(k) .. "=" .. tostring(v) sum = sum + k * 8 end
  table.sort(keys)
  return table.concat(keys, " "), sum
end
print(scan())
run("table.insert(list, 2 ^ 60, 30)")
print(scan())
run("table.insert(list, 2 ^ 61, 40)")
print(scan())

--- a position the program itself computes is past what an integer holds exactly
local list, at = { 1, 2 }, 2 ^ 58
local function put(position) table.insert(list, position, 3) end
put(1)
put(at)
local sum = 0
for k in pairs(list) do sum = sum + k * 2 end
print(sum)
run("return 1")

--- tables filled in branch-dependent field orders preserve exact pairs order
local function make(flip)
  local t = {}
  if false then t.b = 0 end
  if flip then
    t.c = 3; t.b = 2; t.a = 1
  else
    t.a = 1; t.b = 2; t.c = 3
  end
  return t
end
local t1, t2 = make(false), make(true)
print(t1.a, t1.b, t1.c, t2.a, t2.b, t2.c)
run([[
  local function show(t)
    local out = {}
    for k, v in pairs(t) do out[#out + 1] = k .. "=" .. v end
    return table.concat(out, " ")
  end
  local a, b = ...
  print(show(a))
  print(show(b))
  local clone = require("table.clone")
  print(show(clone(a)))
  print(show(clone(b)))
  local buf = require("string.buffer")
  print(show(buf.decode(buf.encode(a))))
  print(show(buf.decode(buf.encode(b))))
]], t1, t2)

--- deleted and re-inserted slotted keys match tombstone reuse and rehash eviction
local t1 = { a = 1, b = 2, c = 3 }
t1.a = nil
t1.d = 4
t1.a = 5
local t2 = { a = 1, b = 2 }
print(t1.a, t1.b, t1.c, t1.d, t2.a, t2.b)
run([[
  local function show(t)
    local out = {}
    for k, v in pairs(t) do out[#out + 1] = tostring(k) .. "=" .. tostring(v) end
    return table.concat(out, " ")
  end
  local a, b = ...
  print(show(a))
  b.a = nil
  b.c = 3; b.d = 4; b.e = 5
  b.a = 9
  print(show(b))
]], t1, t2)

--- never-set layout fields are rejected by next while deleted keys remain valid
local function make(set_gone)
  local t = { a = 1 }
  if false then t.ghost = 99 end
  if set_gone then t.gone = 2; t.gone = nil end
  t.b = 3
  return t
end
local t = make(true)
print(t.a, t.b, t.ghost, t.gone)
run([[
  local t = ...
  local ok_ghost = pcall(next, t, "ghost")
  local ok_gone, k, v = pcall(next, t, "gone")
  print(ok_ghost, ok_gone, k, v)
]], t)

--- mixed slotted fields and non-slotted hash keys keep exact interleaved order
local t = { 10, 20, a = 1 }
t[1.5] = 2
t.b = 3
t[true] = 4
t.c = 5
print(t[1], t[2], t.a, t[1.5], t.b, t[true], t.c)
run([[
  local t, out = ..., {}
  for k, v in pairs(t) do out[#out + 1] = tostring(k) .. "=" .. tostring(v) end
  print(table.concat(out, " "))
]], t)

--- globals assigned in branch-dependent order preserve exact pairs order
local function init_globals(flip)
  if false then GlobalBeta = 0 end
  if flip then
    GlobalBeta = 2
    GlobalAlpha = 1
  else
    GlobalAlpha = 1
    GlobalBeta = 2
  end
end
init_globals(false)
print(GlobalAlpha, GlobalBeta)
run([[
  local out = {}
  for k, v in pairs(_G) do
    if k == "GlobalAlpha" or k == "GlobalBeta" or k == "print" then
      out[#out + 1] = k
    end
  end
  print(table.concat(out, " "))
]])
