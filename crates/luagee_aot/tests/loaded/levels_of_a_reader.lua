-- `load` catches what its reader raises, as a protected call does
local function read(level)
    local _, m = load(function() error("E", level) end)
    return m
end
local function read_deeper(level)
    local m = read(level)
    return m
end
local function read_protected(level)
    local _, m = load(function()
        local _, caught = pcall(error, "E", level)
        error(caught, 0)
    end)
    return m
end
for level = 0, 6 do print(level, read(level), (read_deeper(level))) end
for level = 0, 6 do print(level, read_protected(level)) end
print(coroutine.wrap(function() return (read(3)) end)())
