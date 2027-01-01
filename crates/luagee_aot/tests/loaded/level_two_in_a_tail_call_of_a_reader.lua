local function read()
    local _, m = load(function() return error("E", 2) end)
    return m
end
print(read())
