-- Calls in tail position take no room; calls that nest without end are an error a program can catch, again and again.
function deep (n)
  if n>0 then deep(n-1) end
end
deep(10)
deep(200)
function deep (n) if n>0 then return deep(n-1) else return 101 end end
print(deep(30000) == 101)
a = {}
function a:deep (n) if n>0 then return self:deep(n-1) else return 101 end end
print(a:deep(30000) == 101)
local ops = {}
function ops.even(n) if n == 0 then return "even" end return ops.odd(n - 1) end
function ops.odd(n) if n == 0 then return "odd" end return ops.even(n - 1) end
local which = {ops.even, ops.odd}
print(which[1](100000), which[2](100001))
local function endless(n) return 1 + endless(n + 1) end
for _ = 1, 3 do
  local ok, message = pcall(endless, 1)
  print(ok, message)
end
print(xpcall(endless, function(m) return "handled: " .. m end, 1))
print(coroutine.resume(coroutine.create(function() return endless(1) end)))
local through = setmetatable({}, {__index = function(t, k) return t[k .. "x"] end})
print(pcall(function() return through.a end))
print(pcall(endless, 1))
