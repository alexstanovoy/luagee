-- Sums over loops that end, in all shapes the ranges are followed through.
local function show(...) print(("%.17g "):rep(select("#", ...)):format(...)) end
local function nested(n)
    local a, b, c, d = 0, 0, 5, 0
    for i = 1, 100 do
        a = a + i
        for j = i, 1, -1 do
            b = b + j - i
            c = c - 1
            if j % 2 == 0 then d = d + 3 else d = 1 - d end
        end
        for _ = 1, n do a = a + 1 end
    end
    return a, b, c, d
end
show(nested(3))
local function reset()
    local x, y = 0, 0
    for i = 1, 50 do
        if i % 10 == 0 then x = -i end
        x = x + i
        y = y + x
        for _ = 1, 10 do x = 2 + x end
    end
    return x, y
end
show(reset())
local function jumps()
    local x, n = 0, 0
    for i = 1, 5 do
        ::again::
        x = x + 1
        n = n + 1
        if n % 4 ~= 0 then goto again end
        if i == 3 then goto continue end
        x = x + 100
        ::continue::
    end
    return x, n
end
show(jumps())
local function large()
    local x, y, z = 2 ^ 51 - 40, 0, 2 ^ 53 - 10
    for i = 1, 20 do x = x + i y = y + 2 ^ 48 z = z + 1 end
    return x, y, z, x + 1, z + 1
end
show(large())
local function doubles()
    local x, y = 1, 1
    for i = 1, 60 do x = x + x y = y + y - 1 end
    return x, y
end
show(doubles())
local function fractions()
    local x, y = 0, 0
    for i = 1, 10, 0.5 do x = x + 1 y = y + i end
    for i = 10, 1, -3 do x = x + 1 y = y - i end
    for i = 1, 0 do x = x + 1000 end
    return x, y
end
show(fractions())
local function captured()
    local x = 0
    local function add() x = x + 7 end
    for i = 1, 10 do x = x + 1 add() end
    return x
end
show(captured())
local function outer(n)
    local x = 0
    for i = 1, n do
        while x < i * 3 do x = x + 2 end
        x = x + 1
        for _, v in ipairs({ 1, 2, 3 }) do x = x + v end
    end
    return x
end
show(outer(10), outer(0))
