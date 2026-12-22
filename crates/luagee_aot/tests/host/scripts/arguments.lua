-- What host functions say of arguments they cannot take.
local said = {}

local function try(f)
  local _, message = pcall(f)
  said[#said + 1] = tostring(message)
end

try(function() local n = Double("21") return n end)
try(function() local n = Double() return n end)
try(function() local n = Double({}) return n end)
try(function() local s = Shout("hey", nil) return s end)
try(function() local s = Shout("hey", 2) return s end)
try(function() local s = Shout(print) return s end)
try(function() local s = Shout("hey", "often") return s end)
try(function() local s = Refuse("this") return s end)
try(function() local t = {}; local s = t.Double(1) return s end)
try(function() return Double() end)
return table.concat(said, "\n")
