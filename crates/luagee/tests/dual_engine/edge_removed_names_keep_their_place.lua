-- expect: ok
-- contract: in_contract
-- A removed name that gets a value again is where it was, until its table is rebuilt: the order of `pairs` does not tell
-- whether a collection ran meanwhile. Nothing but the table holds the names here, each use makes them again.

local function name(i) return "a name made while the program runs: " .. i end
local function order(t)
    local text = ""
    for k, v in pairs(t) do text = text .. k:match("%d+$") .. "=" .. v .. " " end
    return text
end
local function garbage()
    local last
    for i = 1, 200 do last = { last and i, name(i) } end
    return last
end

for _, count in ipairs({ 5, 7, 8, 40, 100 }) do
    local t, expected = {}, ""
    for i = 1, count do t[name(i)] = i end
    t[name(5)] = nil
    t[name(2)] = nil
    garbage()
    t[name(2)] = "two"
    t[name(5)] = "five"
    for i = 1, count do expected = expected .. i .. "=" .. (i == 2 and "two" or i == 5 and "five" or i) .. " " end
    assert(order(t) == expected, order(t))
end

-- One more key than there is room for rebuilds the table: what was removed by then is new to it.
local t = {}
for i = 1, 8 do t[name(i)] = i end
t[name(3)] = nil
garbage()
t[name(9)] = 9
garbage()
t[name(3)] = "three"
assert(order(t) == "1=1 2=2 4=4 5=5 6=6 7=7 8=8 9=9 3=three ", order(t))
