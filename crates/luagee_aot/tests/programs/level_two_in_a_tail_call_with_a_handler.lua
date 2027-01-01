local function user()
    local _, m = xpcall(function() return error("E", 2) end, function(m) return m end)
    return m
end
print(user())
