-- Has the host make objects in one of the ways there are, and keeps none.
local how, count = ...
local object = Make()
local function add() return object + object end
local function add_on() local sum = add() return sum end
local function rest(n)
  if n == 0 then return 0 end
  local sum = object + object
  return rest(n - 1)
end
local function halves(n)
  if n <= 1 then local part = object.part return end
  local half = math.floor(n / 2)
  halves(half)
  halves(n - half)
end
local function overflow(n) return 1 + overflow(n + 1) end
local ways = {
  called = function(n) for i = 1, n do Make() end end,
  protected = function(n) for i = 1, n do pcall(Make) end end,
  replaced = function(n) return (("x"):rep(n):gsub("x", function() Make() end)) end,
  added = function(n) for i = 1, n do local sum = object + object end end,
  indexed = function(n) for i = 1, n do local part = object.part end end,
  helped = function(n) for i = 1, n do add() end end,
  led = function(n) for i = 1, n do add_on() end end,
  rested = function(n) rest(n) end,
  halved = function(n) halves(n) end,
  recovered = function(n) pcall(overflow, 1) for i = 1, n do Make() end end,
  resumed = function(n) coroutine.wrap(function() for i = 1, n do Make() end end)() end,
}
ways[how](count)
return count
