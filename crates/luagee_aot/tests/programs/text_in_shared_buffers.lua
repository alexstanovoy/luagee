-- Text put together in buffers: short and long results, `__tostring` that uses the same buffers.
local buffer = require("string.buffer")
local b = buffer.new()
local sees = setmetatable({}, {__tostring = function() b:put("<") return "[" .. tostring(b) .. "|" .. #b .. "]" end})
b:put("a", 1, sees, 2.5); print(tostring(b), #b)
b:putf("%s-%5d-%s", sees, 42, "end"); print(tostring(b))
print(pcall(b.putf, b, "%s %d", "kept?", {})); print(tostring(b))
print(pcall(b.put, b, "x", {}, "y")); print(tostring(b))
print(string.format("%s %s", sees, string.format("%q", "in\n" .. tostring(b))))
for n = 0, 45 do
    local s = ("abcdefghijklmnopqrstuvwxyz0123456789!@#$%^&*()"):sub(1, n)
    local r = s:reverse()
    assert(#r == n and r:reverse() == s, n)
    assert(s:upper():lower() == s, n)
    local t = {[s] = n}
    assert(t[(s .. "+"):sub(1, n)] == n, n)
    assert(s:rep(3, "-") == s .. "-" .. s .. "-" .. s, n)
    assert(table.concat({s, s, n}, ",") == s .. "," .. s .. "," .. n, n)
    print(#s:rep(2), s:rep(2):sub(-3))
end
print()
print(("x"):rep(0), ("x"):rep(-1), (""):rep(10), (""):rep(3, "ab"), ("ab"):rep(1, "--"), ("ab"):rep(19), ("ab"):rep(20) == ("ab"):rep(10):rep(2))
for _, n in ipairs({0, -0.0, 1e15, 1e16, 2 ^ 53, 0.1, -1 / 3, 1e300, 1 / 0, -1 / 0}) do print(n .. "|" .. "v=" .. n) end
local seen = {}
for i = 1, 5000 do seen["key" .. i] = i; seen["a much longer key than the others are " .. i] = -i end
local sum = 0; for i = 1, 5000 do sum = sum + seen["key" .. i] * 2 + seen["a much longer key than the others are " .. i] end print(sum)
local e = buffer.encode({1, "two", {3.5, x = true}, false}); print(#e, buffer.decode(e)[3].x, buffer.decode(buffer.encode(("z"):rep(300))) == ("z"):rep(300))
-- Library functions whose arguments outlive the functions they call.
local loud = setmetatable({}, {__tostring = function() local t = {} for i = 1, 40 do t[i] = {i} end return "loud" .. #t end, __lt = function(a, b) local x, y, z = {}, {}, {} return true end})
print(string.format("%s,%s,%s,%d", loud, "b", loud, 7), select("#", tostring(loud), 1))
print(loud, 1, loud, "x", loud)
print(("a b c"):gsub("%w", function(c) local a, b, d = {c}, {c}, {c} return a[1] .. b[1] .. d[1] end, 2))
print(pcall(string.rep, setmetatable({}, {__tostring = error}), 2))
local s = {3, 1, 2}; table.sort(s, function(a, b) local x, y, z = {a}, {b}, {a, b} return x[1] < y[1] end); print(table.concat(s, " ", 1, 3))
print(table.concat({1, 2, 3}, ", ", 2, 3), (table.foreach and table.foreach({5}, function(k, v) local a, b, c = {}, {}, {} return k + v end)))
print(xpcall(function(...) local a, b, c = {...}, {}, {} error("e" .. #a) end, function(m) local x, y = {}, {} return m .. "!" end, 1, 2, 3))
