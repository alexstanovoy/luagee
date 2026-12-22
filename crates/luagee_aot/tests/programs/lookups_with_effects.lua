-- A lookup through `__index` may call a function or fail, whatever it finds; so may a method's, though it is always the same function.
local calls = 0
local f = function() return "hi" end
local o = setmetatable({}, { __index = function(t, k) calls = calls + 1 return f end })
print(o:m(), calls)
print(o.m(), calls)
local p = setmetatable({}, { __index = o })
print(p:m(), calls)
local s = setmetatable({}, { __index = function(t, k) print("asked", k) return 1 end })
print(pcall(function() return s:m() end))
print(pcall(function() return s.m end))
print(pcall(function() return s.m + 1 end))
if #o > 0 then o.m = f end
print(o:m(), calls)

-- Behind an `__index` that is no table.
M = setmetatable({}, { __index = 6 })
print(pcall(function() return M:x() end))
S = setmetatable({}, { __index = "abc" })
print(pcall(function() return S:x() end))
print(pcall(function() return S.len end) , pcall(function() return S:len() end))
B = setmetatable({}, { __index = true })
print(pcall(function() return B:x() end))
print(pcall(function() return B.x end))
F = setmetatable({}, { __index = function() return 7 end })
print(pcall(function() return F:x() end))

-- A field that is only written where the write fails.
local W = setmetatable({}, { __index = 6 })
local function set() W.x = 1 end
if #W > 3 then set() end
print(pcall(function() return W:x() end))
print(pcall(function() return W.x end))
print(pcall(function() return W.x + 1 end))
print(pcall(function() local v = W.x return v == nil end))

-- A class that finds its methods as they are asked for, and keeps them.
local made = {}
local Lazy = {}
Lazy.__index = function(object, name)
  local function method(self) return name .. " of " .. self.name end
  made[#made + 1] = name
  Lazy[name] = method
  rawset(object, name, method)
  return method
end
local first, second = setmetatable({ name = "first" }, Lazy), setmetatable({ name = "second" }, Lazy)
print(first:run(), first:run(), second:run(), second.stop(first), #made, rawget(second, "run") ~= nil, rawget(first, "stop"))

-- A long chain of tables, that ends in a function, a table, or a value that cannot be indexed.
local function chain(last)
  local t = setmetatable({ last_field = "last" }, { __index = last })
  for i = 1, 5 do t = setmetatable({ ["f" .. i] = i, own = i }, { __index = t }) end
  return t
end
local called = 0
local ends_in_function = chain(function(t, key) called = called + 1 return key .. "?" end)
local ends_in_table = chain({ deep = "deep" })
local ends_in_number = chain(5)
for i = 1, 2 do
  print(ends_in_function.own, ends_in_function.last_field, ends_in_function.deep, ends_in_function.f1, called)
  print(ends_in_table.own, ends_in_table.last_field, ends_in_table.deep, ends_in_table.f1, ends_in_table.none)
  print(pcall(function() return ends_in_number.own, ends_in_number.last_field, ends_in_number.f1 end))
  print(pcall(function() return ends_in_number.deep end))
end
local function class(kind, parent)
  local t = setmetatable({ kind = kind }, parent) t.__index = t
  return t
end
for _, kind in ipairs({ "base", "middle", "upper", "top", "none" }) do
  local function only(name) if name == kind then return name end end
  local Base = setmetatable({ kind = only("base") }, { __index = function(_, key) return "made " .. key end }) Base.__index = Base
  local Middle = setmetatable({ kind = only("middle") }, Base) Middle.__index = Middle
  local Upper = setmetatable({ kind = only("upper") }, Middle) Upper.__index = Upper
  local Top = setmetatable({ kind = only("top") }, Upper) Top.__index = Top
  local object = setmetatable({}, Top)
  print(object.kind, Top.kind, Upper.kind, Middle.kind, Base.kind, object.missing, rawget(object, "kind"))
  local under = setmetatable({}, class(only("top"), class(only("upper"), class(only("middle"), Base))))
  print(under.kind, under.missing)
end

-- A long chain where one table keeps something else in the place in which the others keep the field asked for.
local A = {} A.__index = A
A.first = function() return "A.first" end
A.second = function() return "A.second" end
A.third = function() return "A.third" end
local B = setmetatable({}, A) B.__index = B
B.other = function() return "B.other" end
B.another = function() return "B.another" end
local C = setmetatable({}, B) C.__index = C
C.more = function() return "C.more" end
local D = setmetatable({}, C) D.__index = D
D.most = function() return "D.most" end
local E = setmetatable({}, D) E.__index = E
E.all = function() return "E.all" end
local e = setmetatable({}, E)
print(e.first(), e.second(), e.third(), e.other(), e.another(), e.more(), e.most(), e.all(), e.none)
print(E.first(), E.second(), E.third(), E.other(), E.another(), E.more(), E.most())
print(D.first(), D.second(), D.third(), D.other(), D.another(), D.more())
for i = 1, 2 do
  -- Which function it is, if any, is not known when this is compiled.
  A.first = i == 1 and A.second or nil
  print(e.first and e.first(), E.first and E.first(), D.first and D.first(), C.first and C.first(), B.first and B.first())
end
