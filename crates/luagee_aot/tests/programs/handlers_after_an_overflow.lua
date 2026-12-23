-- Calls nested too deep leave no room for a handler written in Lua; a function of the library is one all the same.
local function endless() endless() return 1 end
print(xpcall(endless, function(e) return "handled: " .. e end))
local fine, trace = xpcall(endless, debug.traceback)
print(fine, #trace, (trace:gsub("\n.*", "")))
print(xpcall(endless, tostring))
print(xpcall(endless, endless))
print(select("#", xpcall(endless, print)))
