-- A text that would be too long is an error, whether or not anybody uses it; one that fits is nobody's concern.
local s, n = ("x"):rep(2 ^ 21), 0
local function joined(a, b) return a .. b .. a end
local function length(a) return #(a .. a .. a) end
local function lowered(a) return (a .. a .. a):lower() end

print(pcall(function() local unused = s .. s .. s return "no error" end))
print(pcall(function() local unused = "a" .. s .. s return "no error" end))
print(pcall(function() joined(s, "y") return "no error" end))
print(pcall(function() length(s) return "no error" end))
print(pcall(function() lowered(s) return "no error" end))
print(pcall(function() local unused = { s .. s .. s } return "no error" end))
print(pcall(function() local unused = (s .. s .. s) == nil return "no error" end))
print(pcall(function() local unused = not (s .. s .. 1) return "no error" end))
print(pcall(function() if (s .. s .. "y") then end return "no error" end))
print(pcall(function() local unused = n > 1 and s .. s .. s return "no error" end))

print(pcall(function() local unused = s .. s return "no error" end))
print(pcall(function() joined("a", n) return "no error" end))
print(pcall(function() local unused = s:upper() .. s:reverse():sub(2) return "no error" end))
print(pcall(function() local unused = "a" .. 1 .. "b" return "no error" end))
