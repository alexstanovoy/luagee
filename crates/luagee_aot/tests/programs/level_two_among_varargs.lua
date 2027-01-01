local function check(...) error(...) end
local function user()
    check("bad value", 2)
end
print(pcall(user))
