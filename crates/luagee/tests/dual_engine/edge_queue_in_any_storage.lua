-- expect: ok
-- contract: in_contract
-- A queue moves out of the list part at the same length whatever room its storage had from the start: `#`, where
-- `table.insert` adds and the order of `pairs` show when that was.

local new, clone = require("table.new"), require("table.clone")
local function pack(...) return { ... } end
local function filled(list, by_insert)
    for i = 1, 5 do
        if by_insert then table.insert(list, i) else list[i] = i end
    end
    return list
end

local function slide(queue)
    local text = ""
    for i = 6, 40 do
        queue[i] = i
        queue[i - 5] = nil
        text = text .. #queue .. " "
    end
    table.insert(queue, "last")
    for k, v in pairs(queue) do text = text .. k .. "=" .. v .. " " end
    return text
end

local expected = ""
for i = 6, 16 do expected = expected .. i .. " " end
expected = expected .. ("0 "):rep(24) .. "1=last 36=36 37=37 38=38 39=39 40=40 "

assert(slide({ 1, 2, 3, 4, 5 }) == expected, "a constructor")
assert(slide({ 1, 2, 3, unpack({ 4, 5 }) }) == expected, "a constructor that ends in a call")
assert(slide(pack(1, 2, 3, 4, 5)) == expected, "varargs")
assert(slide(clone({ 1, 2, 3, 4, 5 })) == expected, "a copy")
assert(slide(filled({})) == expected, "an empty table")
for _, room in ipairs({ 1, 5, 9, 16, 17, 33, 70 }) do
    assert(slide(filled(new(room, 0))) == expected, "room for " .. room)
    assert(slide(filled(new(room, 0), true)) == expected, "room for " .. room .. ", inserted")
end

-- Storage that dead lists leave behind serves the next ones.
local last
for round = 1, 20 do
    for i = 1, 300 do last = { i, i, i, i, i } end
    for i = 1, 30 do
        last = {}
        for k = 1, 12 do last[k] = k end
    end
    assert(slide(filled({})) == expected, "after " .. round .. " rounds of garbage")
    assert(slide(pack(1, 2, 3, 4, 5)) == expected, "after " .. round .. " rounds of garbage, varargs")
end
