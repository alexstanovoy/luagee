-- An error on its way through the host: a handler sees the calls that wait for the host, and no others.
Subscribe("raises", function() error("inner") end)
local function through() Call("raises") end
local _, seen = xpcall(through, function(message) return debug.traceback(message) end)
return seen
