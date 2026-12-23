-- A finalizer whose name nobody can see in the program runs all the same, in the middle of a loop that holds what a global
-- was before.
local t1, t2 = {}, {}
for i = 1, 40 do t1[i], t2[i] = i, i * 100 end
local name = table.concat({ "__", "gc" })
local function dies() getmetatable(newproxy(true))[name] = function() G = t2 end end
local function rounds()
    local changed = 0
    for i = 1, 40 do
        local alias = G
        local before = alias[i]
        for j = 1, 3 do
            local made = { i, j }
            changed = changed + made[1] - i
        end
        if alias[i] ~= before then changed = changed + 1 end
    end
    return changed
end
for turn = 1, 3 do
    G = t1
    dies()
    print(turn, rounds())
    collectgarbage()
    print(G == t2)
end
