-- What a loop's condition says holds behind it only if the loop ends by it.
local x, i = "hello", 0
while x do
    i = i + 1
    if i == 1 then break end
    x = nil
end
print(type(x), x)

local function by_break(stop)
    local item, n = { name = "kept" }, 0
    while item ~= nil do
        n = n + 1
        if n == stop then break end
        if n == 3 then item = nil end
    end
    return type(item), item and item.name
end
print(by_break(1)) print(by_break(2)) print(by_break(5))

local function by_goto(stop)
    local number, n = 1, 0
    while type(number) == "number" do
        n = n + 1
        if n == stop then goto out end
        if n == 2 then number = "text" end
    end
    ::out::
    return type(number), number
end
print(by_goto(1)) print(by_goto(9))

local function from_inside(stop)
    local value, n = 5, 0
    while value do
        for k = 1, 3 do
            n = n + 1
            if n == stop then goto done end
        end
        do if n > 5 then value = false end end
    end
    ::done::
    return value == false, value
end
print(from_inside(2)) print(from_inside(100))

local function repeated(stop)
    local text, n = nil, 0
    repeat
        n = n + 1
        if n == stop then break end
        if n == 2 then text = "set" end
    until text
    return text == nil, text
end
print(repeated(1)) print(repeated(4))

-- The `break` of an inner loop leaves only that one.
local function inner()
    local value, n = "outer", 0
    while value do
        while true do break end
        for _ = 1, 2 do break end
        n = n + 1
        if n == 3 then value = nil end
    end
    return type(value), n
end
print(inner())

-- And with fields and globals in the condition.
local t = { on = true }
Flag = 1
while t.on and Flag do
    if Flag == 1 then break end
    t.on, Flag = false, nil
end
print(t.on, Flag, t.on == true, Flag == 1)
while not (x == nil) do if x == "hello" then break end x = nil end
print(x, x == nil)
