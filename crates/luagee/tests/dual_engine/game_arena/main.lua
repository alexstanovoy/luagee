-- expect: ok
-- contract: in_contract
-- Multi-module game/bot-script workload: entity tables, FSM controllers, BFS pathfinding,
-- priority event bus, and string.buffer checkpoint serialization verified identically on interp & AOT.

local events = require("events")
local grid_mod = require("grid")
local entities_mod = require("entities")
local fsm_mod = require("fsm")
local buffer = require("string.buffer")

local bus = events.new()
local grid = grid_mod.new()
local states = fsm_mod.bot_states()

local counters = { damage = 0, defeats = 0, heals = 0, transitions = 0 }
bus:on("damage", 10, function(ev)
    counters.damage = counters.damage + ev.dmg
    return ev.src * 31 + ev.dst * 17 + ev.dmg
end)
bus:on("defeat", 20, function(ev)
    counters.defeats = counters.defeats + 1
    return ev.src * 100 + ev.dst
end)
bus:on("heal", 5, function(ev)
    counters.heals = counters.heals + ev.amount
    return ev.id * 13 + ev.amount
end)
bus:on("state", 1, function(ev)
    counters.transitions = counters.transitions + 1
    return ev.id * 7 + #ev.to
end)

local entities = {
    entities_mod.new(1, 1, 2, 2, 100, 18, { { 2, 2 }, { 8, 8 }, { 14, 14 } }),
    entities_mod.new(2, 1, 2, 14, 90, 22, { { 2, 14 }, { 8, 9 }, { 14, 3 } }),
    entities_mod.new(3, 1, 4, 8, 110, 15, { { 4, 8 }, { 9, 8 }, { 13, 8 } }),
    entities_mod.new(4, 1, 3, 5, 85, 20, { { 3, 5 }, { 8, 6 }, { 13, 11 } }),
    entities_mod.new(5, 2, 15, 15, 100, 19, { { 15, 15 }, { 9, 9 }, { 3, 3 } }),
    entities_mod.new(6, 2, 15, 2, 95, 21, { { 15, 2 }, { 9, 8 }, { 3, 13 } }),
    entities_mod.new(7, 2, 13, 8, 105, 16, { { 13, 8 }, { 8, 8 }, { 4, 8 } }),
    entities_mod.new(8, 2, 14, 12, 88, 20, { { 14, 12 }, { 8, 10 }, { 4, 4 } }),
}

local machines = {}
for i = 1, #entities do
    machines[i] = fsm_mod.new(entities[i], states, "patrol", bus)
end

local ctx = { entities = entities, grid = grid, bus = bus }
local tick_digest = 0
local checkpoints = 0

for tick = 1, 60 do
    for i = 1, #machines do
        machines[i]:tick(ctx)
    end
    local drained = bus:drain()
    local sum = drained * 19
    for i = 1, #entities do
        sum = (sum + entities[i]:digest() * i) % 1000000007
    end
    tick_digest = (tick_digest * 31 + sum + tick) % 1000000007

    -- Periodic checkpoint serialize/deserialize round-trip via string.buffer.
    if tick % 20 == 0 then
        local snap = {}
        for i = 1, #entities do
            local e = entities[i]
            snap[i] = { id = e.id, x = e.x, y = e.y, hp = e.hp, alive = e.alive, state = machines[i].current }
        end
        local wire = buffer.encode(snap)
        local back = buffer.decode(wire)
        assert(#back == #entities and back[1].id == 1 and back[8].state == machines[8].current)
        checkpoints = checkpoints + #wire
    end
end

local alive_count = 0
for i = 1, #entities do
    if entities[i].alive then alive_count = alive_count + 1 end
end

print(
    "game_arena",
    tick_digest,
    bus.checksum,
    counters.damage,
    counters.defeats,
    counters.heals,
    counters.transitions,
    alive_count,
    checkpoints
)
