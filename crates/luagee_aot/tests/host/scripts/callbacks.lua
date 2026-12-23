-- Functions handed over to the host, which calls them later.
local count = 0

Subscribe("add", function(n)
  count = count + n
  return count
end)

Subscribe("fail", function(code)
  error({ code = code })
end)

Subscribe("double", coroutine.wrap(function(n)
  while true do n = coroutine.yield(n * 2, { n }) end
end))

Subscribe("environment", getfenv)

Subscribe("again", function(depth)
  if depth == 0 then return "bottom" end
  return Call("again", depth - 1)
end)

return function() return count end
