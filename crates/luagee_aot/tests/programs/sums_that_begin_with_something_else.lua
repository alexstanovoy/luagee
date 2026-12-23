-- What a loop adds to is a number after its first round, but not before: how large, only the first sum tells.
local function added(x)
    local big = 0
    for i = 1, 5 do
        if type(x) == "number" and x > 100 then big = big + 1 end
        x = x + 1
    end
    return big, ("%.0f"):format(x)
end
local huge = { __add = function() return 10000000000000000 end }
local function table_or_number(flag)
    local x = flag and 0 or setmetatable({}, huge)
    local big = 0
    for i = 1, 5 do
        if type(x) == "number" and x > 100 then big = big + 1 end
        x = x + 1
    end
    print(flag, big, ("%.0f"):format(x), added(flag and 0 or setmetatable({}, huge)))
end
table_or_number(true) table_or_number(false)

local function text_or_number(flag, text)
    local x = flag and 0 or "10000000000000000"
    local big, whole = 0, 0
    for i = 1, 5 do
        if type(x) == "number" and x > 2 then
            local before = x - 1
            if before > 100 then big = big + 1 end
            if before % 1 == 0 then whole = whole + 1 end
        end
        x = x + 1
    end
    print(flag, big, whole, ("%.0f"):format(x), added(flag and 0 or text))
end
text_or_number(true) text_or_number(false, "10000000000000000") text_or_number(false, "0.5") text_or_number(false, "0x10")

local function proxy_or_number(flag)
    local proxy = newproxy(true)
    getmetatable(proxy).__sub = function() return -1e300 end
    local x, low = flag and 0 or proxy, 0
    for i = 1, 4 do
        if type(x) == "number" and x < -100 then low = low + 1 end
        x = x - 1
    end
    print(flag, low, x)
end
proxy_or_number(true) proxy_or_number(false)

-- In loops in loops, down, by a step that is a number or something else, and where nil comes first.
local function nested(flag)
    local x, low = flag and 0 or setmetatable({}, { __sub = function() return -1e17 end }), 0
    for i = 1, 3 do
        for j = 1, 2 do
            if type(x) == "number" and x < -100 then low = low + 1 end
            x = x - 2
        end
    end
    print(flag, low, x)
end
nested(true) nested(false)
local function step_or_table(flag)
    local x, step, big = 0, flag and 1 or setmetatable({}, huge), 0
    for i = 1, 4 do
        if x > 100 then big = big + 1 end
        x = x + step
    end
    print(flag, big, ("%.0f"):format(x))
end
step_or_table(true) step_or_table(false)
local function nil_first(flag)
    local x, big
    if flag then x = 0 end
    for i = 1, 4 do
        if x and x > 100 then big = i end
        if not x then x = 1e16 end
        x = x + 1
    end
    print(flag, big, ("%.0f"):format(x))
end
nil_first(true) nil_first(false)
