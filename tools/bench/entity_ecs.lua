-- Table/object-heavy ECS workload: dense component arrays, mixed-type entity records, and spatial buckets.
local N = 256
local TICKS = 1200

local entities = {}
local xs, ys, vxs, vys, hps, active = {}, {}, {}, {}, {}, {}
local roles = { "scout", "guard", "medic", "striker" }

for i = 1, N do
    local x = (i * 37) % 1000
    local y = (i * 73) % 1000
    xs[i], ys[i] = x, y
    vxs[i] = ((i * 11) % 7) - 3
    vys[i] = ((i * 13) % 7) - 3
    hps[i] = 50 + (i * 17) % 100
    active[i] = true
    entities[i] = {
        id = i,
        team = i % 4,
        role = roles[1 + (i % 4)],
        power = 5 + (i % 15),
        shield = (i % 2) == 0,
        meta = { level = 1 + (i % 10), score = 0 },
    }
end

local buckets = {}
local checksum = 0

for tick = 1, TICKS do
    for b = 1, 64 do
        buckets[b] = {}
    end

    for i = 1, N do
        if active[i] then
            local nx = (xs[i] + vxs[i] + 1000) % 1000
            local ny = (ys[i] + vys[i] + 1000) % 1000
            xs[i], ys[i] = nx, ny
            local cell = 1 + math.floor(nx / 125) + math.floor(ny / 125) * 8
            local bucket = buckets[cell]
            bucket[#bucket + 1] = i
        end
    end

    for b = 1, 64 do
        local bucket = buckets[b]
        local count = #bucket
        if count >= 2 then
            local first = entities[bucket[1]]
            for k = 2, count do
                local other_idx = bucket[k]
                local other = entities[other_idx]
                if other.team ~= first.team then
                    local dmg = first.power
                    if other.shield then
                        dmg = math.floor(dmg / 2)
                    end
                    local hp = hps[other_idx] - dmg
                    if hp <= 0 then
                        hps[other_idx] = 80 + ((tick + other_idx) % 40)
                        first.meta.score = first.meta.score + 3
                        other.shield = not other.shield
                    else
                        hps[other_idx] = hp
                        first.meta.score = first.meta.score + 1
                    end
                    checksum = (checksum * 31 + first.meta.score + hp + b) % 1000000007
                end
            end
        end
    end
end

local total_score = 0
for i = 1, N do
    total_score = total_score + entities[i].meta.score
end
print(checksum, total_score)
