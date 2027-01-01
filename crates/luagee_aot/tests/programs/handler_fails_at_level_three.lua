local LONG = ("a message longer than sixteen bytes "):rep(4)
local function user() local _, m = xpcall(function() error("R", 0) end, function() error(LONG, 3) end) return m end
print(user())
