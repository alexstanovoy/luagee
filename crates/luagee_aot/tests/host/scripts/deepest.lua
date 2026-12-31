-- Calls itself until there is no room, and drops an object that has a finalizer at one of the levels.
local model, handler, level = ...
local function deeper(n)
  if n == level then newproxy(model) end
  local lists = {}
  for i = 1, 3 do lists[i] = { i } end
  return 1 + deeper(n + 1)
end
return xpcall(function() return deeper(1) end, handler)
