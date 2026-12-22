-- A metamethod of the host's that calls the program, which uses the metamethod again.
local calls = 0
Subscribe("mirror", function(key)
  calls = calls + 1
  if key == "end" then return calls end
  return Mirror[key]
end)
local once = Mirror["end"]
calls = 0
local ok, message = pcall(function() return Mirror.forever end)
return once, ok, message, calls
