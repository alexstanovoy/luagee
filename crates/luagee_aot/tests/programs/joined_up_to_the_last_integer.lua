-- `table.concat` ends at its last item, though that may have no integer after it.
local t = { "one", "two", [2 ^ 53] = "far", [2 ^ 63] = "last", [-2 ^ 63] = "least" }
print(pcall(table.concat, t, ",", 2 ^ 53, 2 ^ 53))
print(pcall(table.concat, t, ",", 2 ^ 63, 2 ^ 63))
print(pcall(table.concat, t, ",", -2 ^ 63, -2 ^ 63))
print(pcall(table.concat, t, ",", 2 ^ 63, 2 ^ 62))
print(table.concat(t, ", ", 2), table.concat(t, ("-"):rep(20)), table.concat(t, "", 3, 2), table.concat({}, "x"))
print((pcall(table.concat, t, ",", 2 ^ 63 - 1024, 2 ^ 63)))
