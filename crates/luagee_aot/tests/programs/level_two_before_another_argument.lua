local function check() error("bad value", 2, nil) end
local function user()
    check()
end
print(pcall(user))
