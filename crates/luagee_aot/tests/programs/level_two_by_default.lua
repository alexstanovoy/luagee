local function fail(message, level)
    level = level or 1
    error(message, level)
end
local function user()
    fail("bad value", 2)
end
local function other()
    fail("bad value")
end
print(pcall(user))
print(pcall(other))
