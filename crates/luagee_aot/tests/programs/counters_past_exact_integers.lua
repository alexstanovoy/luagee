-- Counters start as small whole numbers, but nothing keeps them small: past 2^53 a double skips numbers, and stands still.
local function near(n)
    local x = 0
    for _ = 1, n do x = x + 1 end
    if n == 0 then x = 2251799813685247 end
    x = x + 16
    local box = { x }
    local y = box[1] or 0
    print(("x=%.0f y=%.0f eq=%s"):format(x, y, tostring(x == y)))
end
near(3) near(0)
local function at_the_edge(n)
    local x = 0
    for _ = 1, n do x = x + 1 end
    if n == 0 then x = 9007199254740991 end
    for _ = 1, 3 do x = x + 1 end
    local box = { x, x + 1, x - 1 }
    print(("%.0f %.0f %.0f %.0f"):format(x, box[1] or 0, box[2] or 0, box[3] or 0), x == box[1], x + 1 == x)
end
at_the_edge(3) at_the_edge(0)
local function beyond(n)
    local x = 0
    for _ = 1, n do x = x + 1 end
    if n == 0 then x = 9223372036854775807 end
    for _ = 1, 3 do x = x + 16 end
    local down = 0
    for _ = 1, n do down = down - 1 end
    if n == 0 then down = -9223372036854775808 end
    for _ = 1, 3 do down = down - 16 end
    local box = { x, down }
    print(("%.0f %.0f %.0f %.0f"):format(x, down, box[1] or 0, box[2] or 0), x == box[1], down == box[2], x > 0, down < 0)
end
beyond(3) beyond(0)

local function show(...)
    local out = {}
    for i = 1, select("#", ...) do
        local v = select(i, ...)
        out[i] = type(v) == "number" and ("%.17g"):format(v) or tostring(v)
    end
    print(table.concat(out, " "))
end

local function boxed(n, start)
    local x = 0
    for _ = 1, n do x = x + 1 end
    if n == 0 then x = start end
    x = x + 16
    local box = { x }
    local y = box[1] or 0
    show(x, y, x == y, y - x, box[1] % 7, -y)
end
for _, start in ipairs({ 5, 2 ^ 51 - 1, 2 ^ 51, 2 ^ 53 - 20, 2 ^ 53 - 1, 2 ^ 53, 2 ^ 60, 2 ^ 63, 2 ^ 70, -2 ^ 53, -2 ^ 63 }) do boxed(0, start) end
boxed(3)

-- Steps that no longer change anything, and those that round.
local function steps(start, step, n)
    local x = 0
    for _ = 1, 3 do x = x + step end
    if start then x = start end
    for _ = 1, n do x = x + step end
    show(start, step, x, x + 1, x - 1, x == x + step)
    return x
end
for _, start in ipairs({ 2 ^ 53 - 4, 2 ^ 53, 2 ^ 54, 2 ^ 56, 2 ^ 57, 2 ^ 58, 2 ^ 62, 2 ^ 63 - 1024, 2 ^ 64, 1e300, 1 / 0, 0.5 }) do
    steps(start, 1, 10) steps(start, 3, 10) steps(start, 16, 10)
    steps(-start, -1, 10) steps(-start, -3, 10) steps(-start, -16, 10)
end

local count, times = 2 ^ 53 - 3, 0
while times < 10 do count = count + 1 times = times + 1 end
show(count)
local fields = { n = 2 ^ 53 - 3 }
for _ = 1, 10 do fields.n = fields.n + 1 end
show(fields.n)
Count = 0
for _ = 1, 3 do Count = Count + 1 end
Count = Count + (2 ^ 53 - 5)
for _ = 1, 10 do Count = Count + 1 end
show(Count)

-- Loops whose limit is far away.
local function first(n, start, limit, step)
    local seen, sum = {}, 0
    for i = start, limit, step do
        seen[#seen + 1] = ("%.17g"):format(i)
        sum = sum + i
        if #seen == n then break end
    end
    show(table.concat(seen, ","), sum)
end
first(4, 0, math.huge, 1) first(4, 2 ^ 53 - 2, math.huge, 1) first(4, 2 ^ 53 - 2, 2 ^ 60, 1) first(4, 2 ^ 53 - 2, 2 ^ 60, 3)
first(4, -2 ^ 53 + 2, -math.huge, -1) first(4, 2 ^ 62, 2 ^ 63, 2 ^ 60) first(4, 2 ^ 63 - 2048, math.huge, 1024) first(3, -math.huge, 0, 1)
local seen = 0
for i = 0, math.huge do
    if i > 5 then i = i + 2 ^ 53 show(i, i + 1, i + 2) break end
    seen = seen + i
end
show(seen)
for i = 2 ^ 53 - 2, 2 ^ 53 - 1 do show(i, i + 1, i + 2, i + 3) end
for i = 1, 3 do local far = i + 2 ^ 53 show(far, far + 1, far * 2, far % 10) end

-- Large counters as keys, in text and as bits.
local bit = require("bit")
local function uses(n, start)
    local x = 0
    for _ = 1, n do x = x + 1 end
    if start then x = start + x end
    local t = { [x] = "found", [1] = "one" }
    show(t[x], t[x + 1], t[x - 1], rawget(t, x), next({ [x] = true }))
    show(x .. "", #tostring(x), tostring(-x), bit.tobit(x), bit.band(x, 255), bit.bxor(x, -1), bit.lshift(x, 3), bit.rshift(x, 2))
    show(x % 1000, x / 2, math.floor(x / 3), math.max(x, 1), math.min(x, 1), math.abs(-x), x * x, x ^ 2)
    show(x < 2 ^ 53, x <= 2 ^ 53 + 2, x == 2 ^ 53, ("%d"):format(x), ("%5.1f"):format(x), select("#", x, x))
end
uses(2) uses(2, 2 ^ 31) uses(2, 2 ^ 32) uses(2, 2 ^ 51 - 2) uses(3, 2 ^ 51) uses(1, 2 ^ 53 - 2) uses(3, 2 ^ 53) uses(1, 2 ^ 57) uses(1, -2 ^ 53)

-- Loops that begin where a counter went, up to limits that may be no integers, or NaN.
local function rounds(n, limit, step)
    local start, count, last = 0, 0, nil
    while start < n do start = start + 1 end
    if n == 0 then start = 1125899906842624 end
    if n == -1 then start = -1125899906842624 end
    if step then
        for i = start, limit / 2, -1 do count, last = count + 1, i if count == 3 then break end end
    else
        for i = start, limit / 2 do count, last = count + 1, i if count == 3 then break end end
    end
    show(n, limit, count, last)
end
for _, limit in ipairs({ 21, 20, 1e300, -1e300, 1 / 0, -1 / 0, 0 / 0, 2 ^ 51 + 2, -2 ^ 51 - 2 }) do
    rounds(3, limit) rounds(0, limit) rounds(-1, limit) rounds(3, limit, true) rounds(0, limit, true) rounds(-1, limit, true)
end
local function small(n, limit, by)
    local start, count = 0, 0
    while start < n do start = start + 1 end
    if n == 0 then start = 1125899906842624 end
    local half = (limit % 100) / 3
    for i = start, half do count = count + 1 end
    for i = start, half, by do count = count + 1 if count > 200 then break end end
    show(n, half, count)
end
for _, by in ipairs({ 1, 2, -1 }) do small(3, 64, by) small(0, 64, by) small(0, 0 / 0, by) small(3, 0 / 0, by) end
