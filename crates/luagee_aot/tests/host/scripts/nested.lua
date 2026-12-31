-- Has the library ask for a text that the library is asked for again, and so on. The host gives it at the end. An object
-- that has a finalizer is dropped before. All that happens in a handler or not: a level more, or none.
local model, levels, handles = ...
local function shown(by) return string.format("%s", setmetatable({}, { __tostring = by })) end
local function nest(n)
  if n == 0 then return shown(Folder) end
  return shown(function() return nest(n - 1) end)
end
if model then newproxy(model) end
local lists = {}
for i = 1, 3 do lists[i] = { i } end
if not handles then return pcall(nest, levels) end
return xpcall(error, function() return nest(levels) end)
