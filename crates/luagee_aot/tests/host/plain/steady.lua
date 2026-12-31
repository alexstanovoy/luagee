-- Has the host make objects of a kind, if there is a host, and keeps none. Nobody can tell from this that they have a
-- finalizer.
local kind = {}
local function put(name, value) kind[name] = value end
return function(count, name)
  put(name, Finalizer)
  Make(kind)
  for i = 1, count do Make() end
  return count
end
