-- Allocation/GC-active bot Think() tick callback: manages 24 entities, allocates temporary
-- position vectors, candidate lists, scoring closures, and action proposals each tick so
-- deterministic incremental GC runs steadily across thousands of ticks.
local Entity = {}
Entity.__index = Entity

function Entity.new(id, team, x, y, hp, mp)
    return setmetatable({
        id = id,
        team = team,
        x = x,
        y = y,
        hp = hp,
        mp = mp,
        cooldown = id % 5,
    }, Entity)
end

function Entity:pos()
    return { x = self.x, y = self.y }
end

function Entity:alive()
    return self.hp > 0
end

local entities = {}
for i = 1, 24 do
    entities[i] = Entity.new(i, i % 2, (i * 137) % 1000, (i * 251) % 1000, 50 + (i * 19) % 51, 20 + (i * 7) % 40)
end

local function filter(list, pred)
    local out = {}
    for i = 1, #list do
        local v = list[i]
        if pred(v) then
            out[#out + 1] = v
        end
    end
    return out
end

local function think(tick, acc)
    local actor = entities[(tick - 1) % 24 + 1]
    local origin = actor:pos()
    local enemies = filter(entities, function(u)
        return u:alive() and u.team ~= actor.team
    end)

    local best_score = -1
    local best_id = 0
    local proposals = {}
    for i = 1, #enemies do
        local target = enemies[i]
        local p = target:pos()
        local dx = p.x - origin.x
        local dy = p.y - origin.y
        local dist2 = dx * dx + dy * dy
        local score = (1000000 - dist2) + (100 - target.hp) * 128 + actor.mp * 4
        local action = {
            kind = (dist2 < 160000) and "cast" or "move",
            target_id = target.id,
            score = score,
            vec = { dx = dx, dy = dy },
        }
        proposals[i] = action
        if score > best_score then
            best_score = score
            best_id = target.id
        end
    end

    -- Deterministic entity state step.
    actor.x = (actor.x + (tick * 17 + best_id * 3) % 29 - 14) % 1000
    actor.y = (actor.y + (tick * 13 + best_id * 5) % 29 - 14) % 1000
    actor.hp = (actor.hp + 7) % 100 + 1
    actor.mp = (actor.mp + 5) % 60
    actor.cooldown = (actor.cooldown + 1) % 7

    local top = proposals[1]
    local extra = top and (top.vec.dx + top.vec.dy + top.target_id) or 0
    return (acc + best_id * 31 + #proposals * 7 + extra) % 1000000007
end

return {
    warmup = 200,
    ticks = 2000,
    step = think,
}
