-- An error about a function further up passes those in between, however each of them was called.
local function fail(level) error("E", level) end
local functions = { fail, print }
local function meta(level)
    local function handler() error("E", level) end
    return setmetatable({}, { __index = handler, __add = handler, __call = handler })
end
local reads = {
    { "a call", function(l) fail(l) return 1 end },
    { "a value", function(l) functions[1](l) return 1 end },
    { "a field", function(l) local v = meta(l).x return v end },
    { "a sum", function(l) local v = meta(l) + 1 return v end },
    { "an object", function(l) meta(l)() return 1 end },
    { "an iterator", function(l) for _ in meta(l) do end return 1 end },
    { "a tail call", function(l) return fail(l) end },
    { "a text", function(l) error("E", tostring(l)) return 1 end },
}
local read
local function user(l) local v = read(l) return v end
local function outer(l) local v = user(l) return v end
for _, case in ipairs(reads) do
    read = case[2]
    for level = 0, 5 do print(case[1], level, pcall(outer, level)) end
end
