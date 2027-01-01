-- A level of `error` counts the library's functions between two of Lua's, and names none of them.
local function raise(level) error("E", level) end
local function failing(level) return function() error("E", level) end end
local cases = {
    { "a call", function(l) raise(l) return 1 end },
    { "pcall", function(l) local _, m = pcall(raise, l) return m end },
    { "pcall twice", function(l) local _, _, m = pcall(pcall, raise, l) return m end },
    { "pcall in pcall", function(l) local _, m = pcall(function() local _, m = pcall(raise, l) return m end) return m end },
    { "pcall of error", function(l) local _, m = pcall(error, "E", l) return m end },
    { "pcall twice of error", function(l) local _, _, m = pcall(pcall, error, "E", l) return m end },
    { "pcall of a number", function(l) local _, m = pcall(error, 5, l) return m end },
    { "pcall in a tail call", function(l) return select(2, pcall(raise, l)) end },
    { "xpcall", function(l) local _, m = xpcall(failing(l), function(m) return m end) return m end },
    { "a handler", function(l)
        local _, m = xpcall(failing(1), function() local _, m = pcall(raise, l) return m end)
        return m
    end },
    { "gsub", function(l) local s = string.gsub("a", "a", failing(l)) return s end },
    { "gsub of error", function(l) local s = string.gsub("E" .. l, "(.)(.)", error) return s end },
    { "sort", function(l) table.sort({ 1, 2 }, failing(l)) return 1 end },
    { "sort of error", function(l) table.sort({ l, l }, error) return 1 end },
    { "a field", function(l) local v = setmetatable({}, { __index = failing(l) }).x return v end },
    { "a sum", function(l) local v = setmetatable({}, { __add = failing(l) }) + 1 return v end },
    { "an iterator", function(l) for _ in failing(l) do end return 1 end },
    { "a tail call", function(l) return raise(l) end },
    { "a coroutine", function(l) local _, m = coroutine.resume(coroutine.create(failing(l))) return m end },
    { "pcall in a coroutine", function(l)
        local resumed = coroutine.wrap(function() local _, m = pcall(raise, l) coroutine.yield(m) end)
        local m = resumed()
        return m
    end },
}
for _, case in ipairs(cases) do
    for level = 0, 8 do print(case[1], level, pcall(case[2], level)) end
end
