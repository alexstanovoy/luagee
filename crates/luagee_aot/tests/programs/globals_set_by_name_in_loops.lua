-- A loop that reads a global while it sets globals by names it computes.
G, H = 0, 0
local function set(keys)
    local sum = 0
    for i = 1, 30 do
        _G[keys[i]] = i
        sum = sum + G
    end
    return sum
end
local keys = {}
for i = 1, 30 do keys[i] = "G" end
keys[1], keys[5] = "H", "H"
print(set(keys), G, H)

local function get(keys)
    local sum = 0
    for i = 1, 30 do
        G = G + 1
        sum = sum + _G[keys[i]]
    end
    return sum
end
print(get(keys), G, H)

local function raw(keys)
    local sum = 0
    for i = 1, 30 do
        rawset(_G, keys[i], i * 2)
        sum = sum + G + rawget(_G, keys[i])
        H = H + 1
    end
    return sum, G, H
end
print(raw(keys))

local function through(t, keys)
    local sum = 0
    for i = 1, #keys do
        t[keys[i]] = (t[keys[i]] or 0) + 1
        sum = sum + G * 2 + H
    end
    return sum
end
print(through(_G, keys), through({}, keys), G, H)
local t = { 1, 2, 3 }
List = t
for i = 1, 3 do
    local list = List
    _G["Li" .. "st"] = { i * 10, i * 20, i * 30 }
    t[i] = list[i] + List[i]
end
print(t[1], t[2], t[3])
