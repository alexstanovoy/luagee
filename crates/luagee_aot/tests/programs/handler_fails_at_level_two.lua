local LONG = ("a message longer than sixteen bytes "):rep(4)
local function user() local _, m = xpcall(function() local t = nil t.x = 1 end, function() error(LONG, 2) end) return m end
print(user())
