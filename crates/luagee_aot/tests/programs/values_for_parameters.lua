-- The last argument of a call gives as many values as there are parameters left for them.
local function four(a, b, c, d) return tostring(a) .. tostring(b) .. tostring(c) .. tostring(d) end
local function one(a) return a end
local function none() return "none" end
local function rest(a, ...) return a, select("#", ...), ... end
local object = { name = "o" }
function object:three(a, b, c) return self.name, a, b, c end

local lists = { {}, { 1 }, { 1, 2, 3, 4 }, { 1, 2, 3, 4, 5, 6 }, { 1, nil, 3 }, { nil, 2 }, { n = 1, 7, 8 }, { [2] = 2, [3] = 3 } }
for i = 1, 8 do
  local t = lists[i]
  print(i, four(unpack(t)), four(0, unpack(t)), four(1, 2, 3, unpack(t)), one(unpack(t)))
  print(four(unpack(t, 2)), four(unpack(t, 1, 3)), (four(unpack(t))), none(unpack(t)))
  print(object:three(unpack(t)))
  print(object:three("x", "y", "z", unpack(t)))
  print(rest(unpack(t)))
  local a, b, c = unpack(t)
  local d, e = (unpack(t))
  print(a, b, c, d, e)
end

-- What is taken away in the meantime is still given.
local function pop(t) t[#t] = nil t[#t] = nil return "popped" end
local last = { 1, 2, 3, 4 }
print(four(pop(last), unpack(last)))
last[4] = 4
print(#last, four(unpack(last)))
last[3] = 3
print(#last, four(unpack(last)))
-- There may be more behind what counts as the end.
last[2], last[4] = nil, nil
print(#last, last[3], four(unpack(last)), select("#", unpack(last)))

-- Values of other calls, and of the caller's own `...`.
local function gives(n) if n > 0 then return n, gives(n - 1) end end
for n = 0, 5 do print(four(gives(n)), four("a", gives(n)), object:three(gives(n))) end
local function passes(...) return four(...), four("a", ...), object:three(...) end
print(passes()) print(passes(1, 2)) print(passes(1, 2, 3, 4, 5))
print(four(("a,b"):find(",")), four(("abc"):byte(1, 3)), four(("k=v"):match("(%w)=(%w)")), four(pcall(gives, 2)))
print(four(math.frexp(8)), four(next({ x = 1 })), four(select(2, "a", "b", "c")))

-- What may be called instead of a function takes all it is given.
local callable = setmetatable({}, { __call = function(_, ...) return select("#", ...), ... end })
local class = setmetatable({ four = callable }, { __tostring = function() return "class" end })
for i = 1, 6 do
  local callee = i % 2 == 0 and four or callable
  if i == 4 then class.four = function(_, a) return a end end
  print(callee(unpack(lists[4])))
  print(callee(gives(i)))
  local n, itself, a, b = class:four(unpack(lists[3]))
  print(n, itself == class, a, b)
end

-- More than a call can take, and things that are no tables.
local many = {}
for i = 1, 9000 do many[i] = i end
print(pcall(function() return four(unpack(many)) end))
print(pcall(function() local a, b = unpack(many) return a, b end))
print(pcall(function() return four(unpack(nil)) end))
print(pcall(function() return four(unpack("text")) end))
many = nil

-- In a coroutine, where what gives the values waits first.
local function waits(...) coroutine.yield("waits") return ... end
local thread = coroutine.wrap(function() return four(waits(1, 2, 3)), object:three(waits(unpack { 4, 5 })) end)
print(thread()) print(thread()) print(thread())
