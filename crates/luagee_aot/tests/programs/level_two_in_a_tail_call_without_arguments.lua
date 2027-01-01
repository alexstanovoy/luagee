local function fail() return error("E", 2) end
local function user()
    local _, m = pcall(fail)
    return m
end
print(user())
