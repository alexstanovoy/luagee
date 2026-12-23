-- An assignment to several targets stores the last one first. A `__newindex` that collects then runs while the values and the
-- tables of the other targets are held by nothing but the assignment.

local trash = {}
local function collect()
    collectgarbage()
    for i = 1, 50 do trash[i] = { text = "junk", [1] = "junk" } end
    collectgarbage()
end
local meta = { __newindex = function(_, _, _) collect() end }

local function first_of_one_value(i)
    local t, a = setmetatable({}, meta), nil
    a, t.x = { text = "value " .. i }
    return a.text
end

local function pair(i) return { text = "first " .. i }, { text = "second " .. i } end
local function first_of_several_results(i)
    local t, a = setmetatable({}, meta), nil
    a, t.x = pair(i)
    return a.text
end

local kept
local function table_of_an_earlier_target(i)
    local function make()
        local made = setmetatable({}, { __index = { text = "target " .. i } })
        kept = setmetatable({ made }, { __mode = "v" })
        return made
    end
    local t = setmetatable({}, meta)
    make().field, t.x = "stored", 1
    return kept[1] and kept[1].field
end

local function key_of_an_earlier_target(i)
    local t, u = setmetatable({}, meta), {}
    u["key " .. i .. (" "):rep(40)], u[{ text = "key" }], t.x = "long", "object", 1
    local n = 0
    for k, v in pairs(u) do
        n = n + (type(k) == "table" and k.text == "key" and v == "object" and 1 or 0)
        n = n + (k == "key " .. i .. (" "):rep(40) and v == "long" and 10 or 0)
    end
    return n
end

local function globals_too(i)
    G, H = { text = "global " .. i }, { text = "other " .. i }
    return rawget(_G, "G") and G.text
end

local function while_suspended(i)
    local co = coroutine.wrap(function()
        local t = setmetatable({}, { __newindex = function() coroutine.yield("in between") end })
        local a, b
        a, b, t.x = { text = "one " .. i }, { text = "two " .. i }, 3
        return a.text .. ", " .. b.text
    end)
    local first = co()
    collect()
    return first .. ": " .. co()
end

for i = 1, 4 do
    print(i, first_of_one_value(i), first_of_several_results(i))
    print(table_of_an_earlier_target(i), key_of_an_earlier_target(i))
    print(globals_too(i), while_suspended(i))
end
setmetatable(_G, { __newindex = function(g, k, v) collect() rawset(g, k, v) end })
local function values_for_new_globals(i)
    local a
    a, _G["new" .. i] = { text = "beside a global " .. i }, { text = "a global" }
    return a.text, _G["new" .. i].text
end
for i = 1, 4 do print(values_for_new_globals(i)) end
