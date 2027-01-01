-- expect: ok
-- contract: observes_gc
-- Removed keys of strong and weak tables: a name keeps its place until the table is rebuilt, and takes no memory after
-- that; an object keeps its place as long as something else holds it, and is held by no table.

local function name(i) return "a name made while the program runs: " .. i end
local function order(t)
    local text = ""
    for k, v in pairs(t) do
        text = text .. (type(k) == "string" and k:match("%d+$") or type(k)) .. "=" .. tostring(v) .. " "
    end
    return text
end
local function collect() collectgarbage() collectgarbage() end

for _, mode in ipairs({ "none", "k", "v", "kv" }) do
    local function made() return setmetatable({}, { __mode = mode ~= "none" and mode or nil }) end

    local t = made()
    for i = 1, 7 do t[name(i)] = i end
    t[name(5)] = nil
    t[name(2)] = nil
    collect()
    t[name(2)] = "two"
    t[name(5)] = "five"
    assert(order(t) == "1=1 2=two 3=3 4=4 5=five 6=6 7=7 ", mode .. ": " .. order(t))

    local object, watched, ran = {}, setmetatable({}, { __mode = "v" }), 0
    t = made()
    local function fill()
        local lost, proxy = {}, newproxy(true)
        getmetatable(proxy).__gc = function() ran = ran + 1 end
        watched[1], watched[2] = lost, proxy
        t[t] = 1
        t[object] = 2
        t[lost] = 3
        t[proxy] = 4
        t[t], t[object], t[lost], t[proxy] = nil, nil, nil, nil
    end
    fill()
    collect()
    assert(next(watched) == nil and ran == 1, mode .. ": a removed key is held by its table")
    t[object] = "object"
    t[t] = "itself"
    assert(order(t) == "table=itself table=object ", mode .. ": " .. order(t))

    t = made()
    for i = 1, 40 do t[("x"):rep(20000) .. i] = i end
    for i = 1, 40 do t[("x"):rep(20000) .. i] = nil end
    for i = 1, 40 do t[name(i)] = i end
    collect()
    local before = collectgarbage("count")
    t = nil
    collect()
    assert(before - collectgarbage("count") < 100, mode .. ": names stay after their table was rebuilt")
end
