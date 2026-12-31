-- Has the host make objects in one of the ways there are, and keeps none.
local how, count = ...
local object = Make()
local ways = {
  called = function(n) for i = 1, n do Make() end end,
  protected = function(n) for i = 1, n do pcall(Make) end end,
  replaced = function(n) return (("x"):rep(n):gsub("x", function() Make() end)) end,
  added = function(n) for i = 1, n do local sum = object + object end end,
  indexed = function(n) for i = 1, n do local part = object.part end end,
  resumed = function(n) coroutine.wrap(function() for i = 1, n do Make() end end)() end,
}
ways[how](count)
return count
