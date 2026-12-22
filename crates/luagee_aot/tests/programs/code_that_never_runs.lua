-- Code after a call that always fails: it is never run, and variables only it uses hold nothing it could need.
local M
local a = 0
local b = false
local function f()
  local x = M.nothing(a)
  if a > 0 then a, b = x, a end
  return a, b
end
print(pcall(f))
local function g()
  local t = nil
  local u = 5
  local v = t.x
  local function h() u = u + 1 v = u return u, a, v end
  return h, u
end
print(pcall(g))
local function k()
  local n = 7
  error("no", 0)
  local function h() n = n + 1 return n end
  return h, n
end
print(pcall(k))
local function never() error("never", 0) end
local function m()
  local n = 7
  never()
  local function h() n = n + 1 return n end
  return h, n
end
print(pcall(m))
local list = {}
local q = 0
list[1] = function() q = M.nothing() if q > 0 then print(q) end end
list[2] = function() q = 2 return "two" end
print(pcall(list[1]))
print(list[2]())
local function make(limit)
  local fns = {}
  local s = 0
  local r = limit
  fns[1] = function() s = M.nothing() if s > 0 then print(s) end end
  fns[2] = function() s = 2 r = r + 1 return "two", r end
  return fns
end
for i = 1, 2 do
  local fns = make(i)
  print(pcall(fns[1]))
  print(fns[2]())
  print(fns[2]())
end
local function mold(limit)
  local fns = {}
  local s = 0
  local r = limit
  fns[1] = function() s = M.nothing() if s > 0 then print(s) end end
  fns[2] = function() r = r + 1 return "two", r end
  return fns
end
for i = 1, 2 do
  local fns = mold(i)
  print(pcall(fns[1]))
  print(fns[2]())
  print(fns[2]())
end
local function cast(limit)
  local fns = {}
  local s = M.nothing(limit)
  fns[1] = function() return s end
  return fns
end
print(pcall(cast, 1))
print(pcall(cast, 2))
-- Numbers in arms no run gets to.
local function arms(x)
  if M.nothing then return 1
  elseif -(237 - 0.5) then return 2
  elseif (7 - 0.5) ^ 2 > -x then return -(x - 1) end
end
print(pcall(arms, 1))
