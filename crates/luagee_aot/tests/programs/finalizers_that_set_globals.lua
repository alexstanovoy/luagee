-- A finalizer runs wherever a loop makes objects; what a local took from a global before stays.
local t1, t2 = {}, {}
for i = 1, 400 do t1[i], t2[i] = i, i * 100 end
G, N = t1, 0
do
    -- What waits for its finalizer when the loop starts is collected inside of it.
    local function dies() getmetatable(newproxy(true)).__gc = function() G = t2 end end
    local changed, kept = 0, {}
    for turn = 1, 3 do
        G = t1
        dies()
        for i = 1, 40 do
            local alias = G
            local before = alias[i]
            local made = { i, i + 1, i + 2, i + 3 }
            kept[i % 4] = made
            if alias[i] ~= before then changed = changed + 1 end
        end
    end
    print(changed)
    collectgarbage()
    G = t1
end
do
    local function dies() getmetatable(newproxy(true)).__gc = function() N = N + 1 end end
    local lost = 0
    for turn = 1, 3 do
        dies()
        for i = 1, 40 do
            local n = N
            local made = { i, i + 1 }
            local again = n
            if N ~= n and again == N or made[1] ~= i then lost = lost + 1 end
        end
    end
    collectgarbage()
    print(lost, N)
    N = 0
end
local function dies()
    getmetatable(newproxy(true)).__gc = function() G, N = t2, N + 1 end
end
local sum, before = 0, 0
for i = 1, 400 do
    local alias, n = G, N
    if i == 10 then dies() end
    local made = { i, i + 1, i + 2, i + 3 }
    if n ~= N then before = before + 1 end
    sum = sum + (alias == t1 and alias[i] or alias[i] / 100) + made[1] - i
end
print(sum, before <= 1)
collectgarbage()
print(G == t2, N)

local total = 0
for i = 1, 200 do
    local n = N
    if i % 50 == 0 then dies() end
    local text = "piece " .. i .. " of text"
    local again = N
    total = total + #text + (again - n) * 0 + (n <= again and 0 or 1000)
end
collectgarbage()
print(total, N)
