-- Loaded code changes globals that compiled code relies on. Every case is a program of its own, after these lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end

--- a function is replaced by another one
function foo(x) return x * 2 end
local function calls(n)
  local s = 0
  for i = 1, n do
    s = s + foo(i)
    if i == 3 then run("foo = function(x) return x + 1000 end") end
  end
  return s
end
print(foo(4), calls(6), foo(4))

--- a function is replaced from two calls below
function foo(x) return x * 2 end
local function change(i) if i == 2 then run("function foo(x) return 'new ' .. x end") end return i end
local function middle(i) return change(i) + 1 end
local function outer(n)
  local t = {}
  for i = 1, n do t[#t + 1] = tostring(foo(middle(i))) end
  return table.concat(t, " ")
end
print(outer(4))

--- a function becomes nil and calling it is an error with its name
function foo(x) return x end
local function calls() return foo(1) + 1 end
print(calls())
run("foo = nil")
print(pcall(calls))
print(foo)

--- a function becomes a table that can be called
function foo(x) return x end
local function calls(x) return foo(x) end
print(calls(1))
run("foo = setmetatable({ n = 10 }, { __call = function(self, x) return self.n + x end })")
print(calls(1), foo.n)

--- a function becomes one of the library
function foo(x) return x + 1 end
local function calls(x) return foo(x) end
print(calls(1))
run("foo = tostring")
print(calls(1) .. "!", type(calls(2)))

--- a function is put back
function foo(x) return x + 1 end
local first = foo
local function calls(x) return foo(x) end
run("foo = function() return 'other' end")
print(calls(1))
run("foo = ...", first)
print(calls(1), foo == first)

--- a number becomes a string
level = 1
local function next_level() level = level + 1 return level end
print(next_level())
run("level = '7'")
print(next_level(), level)
run("level = 'high'")
print(pcall(next_level))

--- a number becomes a table with arithmetic
score = 5
local function twice() return score * 2 end
print(twice())
run("score = setmetatable({}, { __mul = function(_, n) return 'multiplied by ' .. n end })")
print(twice())

--- a whole number becomes a fraction and then not a number
size = 3
local function rest(n) return n % size, size, size == size end
print(rest(10))
run("size = 2.5")
print(rest(10))
run("size = 0 / 0")
local r, _, same = rest(10)
print(r ~= r, same)

--- a whole number becomes negative and huge
size = 7
local function use() return -11 % size, 5 % size, size * size end
print(use())
run("size = -7")
print(use())
run("size = 2 ^ 60")
print(use())
run("size = -(0)")
print(size, 1 / size)

--- a boolean becomes nil and a word
enabled = true
local function state() if enabled == false then return "off" elseif enabled then return "on" else return "unset" end end
print(state())
run("enabled = false") print(state())
run("enabled = nil") print(state())
run("enabled = 'yes'") print(state(), enabled)

--- a constant written once gets another value of its kind
Speed = 5
local function distance(t) return Speed * t end
print(distance(3))
run("Speed = 7")
print(distance(3))

--- a constant that chooses a branch changes
Mode = "fast"
local function choose() if Mode == "fast" then return 1 end return Mode end
print(choose())
run("Mode = 'slow'")
print(choose())

--- a global that is only tested for gets defined
local function tick() if OnTick then return OnTick("tick") end return "nobody" end
print(tick())
run("function OnTick(what) return 'heard ' .. what end")
print(tick())
run("OnTick = nil")
print(tick())

--- a global that is only read gets defined
local function debugging() if DEBUG then return "debugging" end return DEBUG end
print(debugging())
run("DEBUG = 1")
print(debugging())

--- a global read by a computed name
Known = 1
local function read(name) return _G[name] end
print(read("Known"), read("Un" .. "known"))
run("Known, Unknown = 'changed', 'here'")
print(read("Known"), read("Un" .. "known"))

--- globals are written through every way there is
a, b, c, d = 1, 2, 3, 4
local function sum() return a + b + c + d end
print(sum())
run("a = 10") print(sum())
run("_G.b = 20") print(sum())
run("rawset(_G, 'c', 30)") print(sum())
run("getfenv(0).d = 40") print(sum())
run("local t = _G for k, v in pairs({ a = 1.5 }) do t[k] = v end") print(sum())

--- the table of globals gets a handler for absent ones
local function missing() return Absent end
print(missing())
run("setmetatable(_G, { __index = function(_, k) return 'no ' .. k end })")
print(missing(), rawget(_G, "Absent"))
run("setmetatable(_G, nil)")
print(missing())

--- the table of globals gets a table for absent ones
local function missing() return Absent end
print(missing())
run("setmetatable(_G, { __index = { Absent = 'found' } })")
print(missing())

--- the table of globals refuses new ones
Present = 1
local function define() Present = Present + 1 Fresh = Present return Present end
local ok, err = pcall(define)
print(ok, err, Fresh)
run("Fresh = nil setmetatable(_G, { __newindex = function(_, k, v) error('no new global ' .. k .. ' = ' .. v, 2) end })")
print(pcall(define))
print(Present, rawget(_G, "Fresh"))

--- the table of globals is listed
One, Two = 1, "two"
local function reads() return One, Two end
print(reads())
print(run([[
  local names = {}
  for k, v in pairs(_G) do if k == "One" or k == "Two" or k == "math" then names[#names + 1] = k .. " " .. type(v) end end
  table.sort(names)
  return table.concat(names, ", ")
]]))
print(run("local n = 0 for k in next, _G do n = n + 1 end local m = 0 for k in pairs(_G) do m = m + 1 end return n == m, n > 20"))

--- a global is removed while the globals are listed
One, Two, Three = 1, 2, 3
local function sum() return (One or 0) + (Two or 0) + (Three or 0) end
print(sum())
run("for k, v in pairs(_G) do if type(v) == 'number' then _G[k] = nil end end")
print(sum(), One, Two, Three)

--- _G itself is replaced
Shared = 1
local function through() return _G.Shared, Shared end
print(through())
run("_G = { Shared = 'other' }")
print(through())
run("Shared = 2")
print(through())

--- a chunk that changes nothing is run many times
value = 0
local function add(n) for _ = 1, n do value = value + 1 end return value end
for i = 1, 5 do run("local t = {} for i = 1, 10 do t[i] = value + i end local_result = #t") print(add(i)) end
print(local_result)

--- a counter of both sides
count = 0
local function up() count = count + 1 return count end
for _ = 1, 3 do up() run("count = count + 10") end
print(count, up())

--- the same chunk is run twice
function foo() return "first" end
local function say() return foo() end
local chunk = loadstring("local before = foo foo = function() return 'around ' .. before() end --" .. tostring(1))
print(say()) chunk() print(say()) chunk() print(say())

--- two globals swap their functions
function left() return "left" end
function right() return "right" end
local function both() return left() .. " " .. right() end
print(both())
run("left, right = right, left")
print(both())

--- a function changes the global it is called by
function step() run("function step() return 'second' end") return "first" end
local function twice() local a = step() local b = step() return a, b end
print(twice())

--- a recursive function is replaced in the middle
function depth(n) if n == 5 then run("function depth(n) return 'ended at ' .. n end") end if n == 0 then return 0 end return depth(n - 1) end
print(depth(10))
print(depth(10))
