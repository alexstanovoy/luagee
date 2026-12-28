-- Self-contained deterministic game-script macro workload: 16x16 BFS pathfinding, 16 FSM bots, and event bus.
local W, H = 16, 16
local DIRS = { { 1, 0 }, { -1, 0 }, { 0, 1 }, { 0, -1 } }

local function gkey(x, y)
    return (y - 1) * W + x
end

local blocked = {}
for y = 3, 14 do
    if y ~= 7 and y ~= 10 then
        blocked[gkey(6, y)] = true
        blocked[gkey(11, y)] = true
    end
end
for x = 7, 10 do
    if x ~= 8 then
        blocked[gkey(x, 4)] = true
        blocked[gkey(x, 13)] = true
    end
end

local function next_step(sx, sy, gx, gy)
    if sx == gx and sy == gy then
        return sx, sy, 0
    end
    local start_k, goal_k = gkey(sx, sy), gkey(gx, gy)
    local qx, qy = { sx }, { sy }
    local head, tail = 1, 1
    local parent = { [start_k] = -1 }
    local dist = { [start_k] = 0 }
    local found = false
    while head <= tail do
        local cx, cy = qx[head], qy[head]
        head = head + 1
        local ck = gkey(cx, cy)
        if ck == goal_k then
            found = true
            break
        end
        local cd = dist[ck]
        for i = 1, 4 do
            local nx, ny = cx + DIRS[i][1], cy + DIRS[i][2]
            if nx >= 1 and nx <= W and ny >= 1 and ny <= H then
                local nk = gkey(nx, ny)
                if not blocked[nk] and not parent[nk] then
                    parent[nk] = ck
                    dist[nk] = cd + 1
                    tail = tail + 1
                    qx[tail] = nx
                    qy[tail] = ny
                end
            end
        end
    end
    if not found then
        return sx, sy, -1
    end
    local cur = goal_k
    while parent[cur] ~= start_k do
        cur = parent[cur]
    end
    return ((cur - 1) % W) + 1, math.floor((cur - 1) / W) + 1, dist[goal_k]
end

local Bus = {}
Bus.__index = Bus
function Bus.new()
    return setmetatable({ handlers = {}, queue = {}, checksum = 0, dispatched = 0 }, Bus)
end
function Bus:on(kind, prio, fn)
    local list = self.handlers[kind]
    if not list then
        list = {}
        self.handlers[kind] = list
    end
    list[#list + 1] = { prio = prio, seq = #list + 1, fn = fn }
    table.sort(list, function(a, b)
        if a.prio ~= b.prio then return a.prio > b.prio end
        return a.seq < b.seq
    end)
end
function Bus:emit(kind, ev)
    local q = self.queue
    q[#q + 1] = { kind = kind, ev = ev }
end
function Bus:drain()
    while #self.queue > 0 do
        local batch = self.queue
        self.queue = {}
        for i = 1, #batch do
            local item = batch[i]
            local list = self.handlers[item.kind]
            if list then
                for j = 1, #list do
                    local v = list[j].fn(item.ev)
                    self.dispatched = self.dispatched + 1
                    self.checksum = (self.checksum * 33 + v + self.dispatched) % 1000000007
                end
            end
        end
    end
end

local Bot = {}
Bot.__index = Bot
function Bot.new(id, team, x, y, hp, atk, waypoints)
    return setmetatable({
        id = id, team = team, x = x, y = y, hp = hp, max_hp = hp, atk = atk,
        home_x = x, home_y = y, cooldown = 0, state = "patrol",
        waypoints = waypoints, wp = 1, kills = 0, steps = 0, respawn = 0,
    }, Bot)
end
function Bot:dist(other)
    return math.abs(self.x - other.x) + math.abs(self.y - other.y)
end

local bus = Bus.new()
local stats = { dmg = 0, kills = 0, heals = 0, moves = 0 }
bus:on("dmg", 10, function(e) stats.dmg = stats.dmg + e.v return e.a * 17 + e.b * 31 + e.v end)
bus:on("kill", 20, function(e) stats.kills = stats.kills + 1 return e.a * 101 + e.b end)
bus:on("heal", 5, function(e) stats.heals = stats.heals + e.v return e.id * 13 + e.v end)
bus:on("state", 1, function(e) return e.id * 7 + #e.to end)

local bots = {}
for i = 1, 16 do
    local team = (i <= 8) and 1 or 2
    local x = (team == 1) and (1 + (i % 4)) or (12 + (i % 4))
    local y = 1 + ((i * 3) % 14)
    local mid_y = (i % 2 == 0) and 7 or 10
    local tx = (team == 1) and 14 or 3
    bots[i] = Bot.new(i, team, x, y, 80 + (i % 5) * 10, 14 + (i % 4) * 3, {
        { x, y }, { 8, mid_y }, { tx, 17 - y },
    })
end

local function step_bot(b, tx, ty)
    local nx, ny, d = next_step(b.x, b.y, tx, ty)
    if d > 0 then
        b.x, b.y = nx, ny
        b.steps = b.steps + 1
        stats.moves = stats.moves + 1
    end
    return d
end

local function nearest_enemy(b)
    local best, best_d = nil, 9999
    for i = 1, #bots do
        local o = bots[i]
        if o.respawn == 0 and o.team ~= b.team then
            local d = b:dist(o)
            if d < best_d then best, best_d = o, d end
        end
    end
    return best, best_d
end

local digest = 0
for tick = 1, 140 do
    for i = 1, #bots do
        local b = bots[i]
        if b.respawn > 0 then
            b.respawn = b.respawn - 1
            if b.respawn == 0 then
                b.x, b.y, b.hp, b.state = b.home_x, b.home_y, b.max_hp, "patrol"
            end
        else
            if b.cooldown > 0 then b.cooldown = b.cooldown - 1 end
            local next_st = nil
            if b.state == "patrol" then
                local e, d = nearest_enemy(b)
                if e and d <= 7 then
                    next_st = "chase"
                else
                    local wp = b.waypoints[b.wp]
                    if step_bot(b, wp[1], wp[2]) <= 1 then
                        b.wp = (b.wp % #b.waypoints) + 1
                    end
                end
            elseif b.state == "chase" then
                if b.hp * 4 <= b.max_hp then
                    next_st = "flee"
                else
                    local e, d = nearest_enemy(b)
                    if not e or d > 11 then
                        next_st = "patrol"
                    elseif d <= 1 then
                        next_st = "attack"
                    else
                        step_bot(b, e.x, e.y)
                    end
                end
            elseif b.state == "attack" then
                if b.hp * 4 <= b.max_hp then
                    next_st = "flee"
                else
                    local e, d = nearest_enemy(b)
                    if not e then
                        next_st = "patrol"
                    elseif d > 1 then
                        next_st = "chase"
                    elseif b.cooldown == 0 then
                        local dmg = math.min(b.atk, e.hp)
                        e.hp = e.hp - dmg
                        b.cooldown = 2
                        bus:emit("dmg", { a = b.id, b = e.id, v = dmg })
                        if e.hp <= 0 then
                            e.respawn = 5
                            b.kills = b.kills + 1
                            bus:emit("kill", { a = b.id, b = e.id })
                        end
                    end
                end
            elseif b.state == "flee" then
                if step_bot(b, b.home_x, b.home_y) <= 1 then
                    next_st = "recover"
                end
            elseif b.state == "recover" then
                local gain = math.min(14, b.max_hp - b.hp)
                b.hp = b.hp + gain
                if gain > 0 then bus:emit("heal", { id = b.id, v = gain }) end
                if b.hp * 5 >= b.max_hp * 4 then next_st = "patrol" end
            end
            if next_st and next_st ~= b.state then
                bus:emit("state", { id = b.id, from = b.state, to = next_st })
                b.state = next_st
            end
        end
    end
    bus:drain()
    local row = 0
    for i = 1, #bots do
        local b = bots[i]
        row = (row + b.x * 13 + b.y * 29 + b.hp * 7 + b.kills * 97 + b.steps) % 1000000007
    end
    digest = (digest * 31 + row + tick) % 1000000007
end

print(digest, bus.checksum, stats.dmg, stats.kills, stats.heals, stats.moves)
