-- Finite state machine controller (Patrol / Chase / Attack / Flee / Recover) for game_arena.
local M = {}

local Machine = {}
Machine.__index = Machine

function M.new(entity, states, initial, bus)
    local m = setmetatable({
        entity = entity,
        states = states,
        current = initial,
        ticks_in_state = 0,
        transitions = 0,
        bus = bus,
    }, Machine)
    local s = states[initial]
    if s and s.enter then
        s.enter(entity, m)
    end
    return m
end

function Machine:transition(next_state)
    if next_state == self.current then
        return
    end
    local prev = self.states[self.current]
    if prev and prev.exit then
        prev.exit(self.entity, self)
    end
    local from = self.current
    self.current = next_state
    self.ticks_in_state = 0
    self.transitions = self.transitions + 1
    self.bus:emit("state", { id = self.entity.id, from = from, to = next_state })
    local nxt = self.states[next_state]
    if nxt and nxt.enter then
        nxt.enter(self.entity, self)
    end
end

function Machine:tick(ctx)
    if not self.entity.alive then
        return
    end
    if self.entity.cooldown > 0 then
        self.entity.cooldown = self.entity.cooldown - 1
    end
    self.ticks_in_state = self.ticks_in_state + 1
    local s = self.states[self.current]
    local next_state = s.tick(self.entity, self, ctx)
    if next_state and next_state ~= self.current then
        self:transition(next_state)
    end
end

function M.bot_states()
    local function step_toward(e, grid, tx, ty)
        local nx, ny, d = grid:next_step(e.x, e.y, tx, ty)
        if d > 0 then
            e.x, e.y = nx, ny
            e.steps = e.steps + 1
        end
        return d
    end

    return {
        patrol = {
            tick = function(e, _, ctx)
                local enemy, dist = e:nearest_enemy(ctx.entities)
                if enemy and dist <= 6 then
                    return "chase"
                end
                local wp = e.waypoints[e.wp_idx]
                local d = step_toward(e, ctx.grid, wp[1], wp[2])
                if d <= 1 then
                    e.wp_idx = (e.wp_idx % #e.waypoints) + 1
                end
                return nil
            end,
        },
        chase = {
            tick = function(e, _, ctx)
                if e.hp * 4 <= e.max_hp then
                    return "flee"
                end
                local enemy, dist = e:nearest_enemy(ctx.entities)
                if not enemy then
                    return "patrol"
                end
                if dist <= 1 then
                    return "attack"
                end
                if dist > 10 then
                    return "patrol"
                end
                step_toward(e, ctx.grid, enemy.x, enemy.y)
                return nil
            end,
        },
        attack = {
            tick = function(e, _, ctx)
                if e.hp * 4 <= e.max_hp then
                    return "flee"
                end
                local enemy, dist = e:nearest_enemy(ctx.entities)
                if not enemy then
                    return "patrol"
                end
                if dist > 1 then
                    return "chase"
                end
                if e.cooldown == 0 then
                    enemy:apply_damage(e.atk, e, ctx.bus)
                    e.cooldown = 2
                end
                return nil
            end,
        },
        flee = {
            tick = function(e, _, ctx)
                local home = e.waypoints[1]
                local d = step_toward(e, ctx.grid, home[1], home[2])
                if d <= 1 then
                    return "recover"
                end
                return nil
            end,
        },
        recover = {
            tick = function(e, m, ctx)
                e:heal(12, ctx.bus)
                if e.hp * 5 >= e.max_hp * 4 or m.ticks_in_state >= 4 then
                    return "patrol"
                end
                return nil
            end,
        },
    }
end

return M
