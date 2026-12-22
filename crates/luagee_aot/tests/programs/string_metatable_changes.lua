-- A program may change what strings do.
local mt = getmetatable("")
mt.__add = function(a, b) return "add(" .. tostring(a) .. "," .. tostring(b) .. ")" end
mt.__call = function(s, ...) return "call", s, ... end
mt.__newindex = function(s, k, v) print("set", s, k, v) end
print("x" + 1, 1 + "y", "2" + 3)
print(("abc")(1, 2));
("abc").field = 7
print(("abc"):upper(), ("abc").len == string.len)
mt.__index = function(s, k) if type(k) == "number" then return string.sub(s, k, k) end return string[k] end
print(("hello")[2], ("hello"):rep(2), ("hi").nothing)
mt.__unm = function(s) return s:reverse() end
print(-"abc", pcall(function() return -{} end))
mt.__lt = function(a, b) return "never" end
print("a" < "b", pcall(function() return "a" < 1 end))
mt.__concat = function(a, b) return "concat" end
print("a" .. "b", pcall(function() return "a" .. {} end))
mt.__len = function() return 99 end
print(#"abc")
mt.__eq = function() return true end
print("a" == "b")
