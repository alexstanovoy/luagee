local LONG = ("a message longer than sixteen bytes "):rep(4)
local function user() local _, m = xpcall(function() error("R", 0) end, function() return error(LONG, 2) end) return m end
print(user())
