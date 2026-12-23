-- `string.byte` fails for more values than a call may return, whether they are used or not.
local long = ("x"):rep(300000)
print((pcall(function() local _ = long:byte(1, -1) end)), (pcall(function() return (long:byte(1, 300000)) end)))
print((pcall(function() long:byte(1, 100) end)), select("#", long:byte(1, 100)), (pcall(function() local _ = ("abc"):byte(1, -1) end)))
print((pcall(function() local _ = string.byte(long, 1, #long) end)), long:byte(5), long:byte(300001))
