-- What the expressions and statements of the other files are about. The compiler knows none of these values.
local s, n, t, f = tostring(12345) .. "abc", #tostring(12345), { 5, 3, 4 }, function(...) return ... end
local u = setmetatable({}, {
    __index = function(_, k) return k end,
    __tostring = function() return "u" end,
    __len = function() return 3 end,
    __concat = function() return "c" end,
    __call = function(_, x) return x end,
    __eq = function() return true end,
    __lt = function() return true end,
    __le = function() return true end,
    __unm = function() return 1 end,
    __add = function() return 2 end,
})
for i = 1, 2 do t[#t + 1] = i end
local function shown(...)
    local texts = {}
    for i = 1, select("#", ...) do
        local value = select(i, ...)
        local kind = type(value)
        texts[i] = (kind == "string" or kind == "number") and value or value == nil and "nil" or kind
    end
    return table.concat(texts, " ")
end
