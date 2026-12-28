-- Entity/component table model and spatial targeting queries for game_arena.
local M = {}

local Entity = {}
Entity.__index = Entity

function M.new(id, team, x, y, hp, atk, waypoints)
    return setmetatable({
        id = id,
        team = team,
        x = x,
        y = y,
        hp = hp,
        max_hp = hp,
        atk = atk,
        cooldown = 0,
        waypoints = waypoints,
        wp_idx = 1,
        kills = 0,
        damage_dealt = 0,
        steps = 0,
        alive = true,
    }, Entity)
end

function Entity:dist(other)
    return math.abs(self.x - other.x) + math.abs(self.y - other.y)
end

function Entity:apply_damage(amount, attacker, bus)
    if not self.alive then
        return 0
    end
    local actual = amount
    if actual > self.hp then
        actual = self.hp
    end
    self.hp = self.hp - actual
    attacker.damage_dealt = attacker.damage_dealt + actual
    bus:emit("damage", { src = attacker.id, dst = self.id, dmg = actual })
    if self.hp <= 0 then
        self.alive = false
        attacker.kills = attacker.kills + 1
        bus:emit("defeat", { src = attacker.id, dst = self.id })
    end
    return actual
end

function Entity:heal(amount, bus)
    if not self.alive then
        return 0
    end
    local before = self.hp
    self.hp = math.min(self.max_hp, self.hp + amount)
    local gained = self.hp - before
    if gained > 0 then
        bus:emit("heal", { id = self.id, amount = gained })
    end
    return gained
end

function Entity:nearest_enemy(all)
    local best, best_d = nil, 9999
    for i = 1, #all do
        local other = all[i]
        if other.alive and other.team ~= self.team then
            local d = self:dist(other)
            if d < best_d or (d == best_d and best and other.id < best.id) then
                best, best_d = other, d
            end
        end
    end
    return best, best_d
end

function Entity:digest()
    return (self.id * 131 + self.x * 17 + self.y * 29 + self.hp * 7 + self.kills * 97 + self.damage_dealt * 3 + self.steps)
        % 1000000007
end

return M
