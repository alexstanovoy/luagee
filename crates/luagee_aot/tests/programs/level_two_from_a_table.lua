local LEVELS = { caller = 2, here = 1 }
local function check(how)
    error("bad value", LEVELS[how])
end
local function user(how)
    check(how)
end
print(pcall(user, "caller"))
print(pcall(user, "here"))
