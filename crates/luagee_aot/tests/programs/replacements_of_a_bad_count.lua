-- `gsub` writes a number out as the replacement before it looks at the count, and that is paid for.
local gsub = string.gsub
for _, by in ipairs({ 42, 1 / 3, 1e300, "x" }) do
    print(pcall(string.gsub, "abc", "b", by, {}))
    print(pcall(gsub, "abc", "b", by, "no number"))
    print(pcall(string.gsub, "abc", "b", by, 1))
    print(pcall(function() local s, n = ("abc"):gsub("b", by, {}) return s, n end))
    print(coroutine.wrap(function() return pcall(string.gsub, "abc", "b", by, {}) end)())
end
print(pcall(function() local s, n = ("abc"):gsub("b", 1 / 3, {}) return s, n end))
