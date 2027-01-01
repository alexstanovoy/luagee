local raise = { error, print }
local function check(i) raise[i]("bad value", 2) end
local function user(i)
    check(i)
end
print(pcall(user, 1))
print(pcall(user, 2))
