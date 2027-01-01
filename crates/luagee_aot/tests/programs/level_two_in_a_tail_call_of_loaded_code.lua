local f = loadstring("return error('E', 2)", "@loaded.lua")
local function user()
    local _, m = pcall(f)
    return m
end
print(user())
