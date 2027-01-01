local function check(deep)
    error("bad value", deep and 2 or 1)
end
local function user(deep)
    check(deep)
end
print(pcall(user, true))
print(pcall(user, false))
