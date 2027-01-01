local proxy = setmetatable({}, { __index = function(_, key)
    return error("no field " .. key, 2)
end })
local function read(t)
    local v = t.missing
    return v
end
local function reader()
    local v = read(proxy)
    return v
end
print(pcall(reader))
