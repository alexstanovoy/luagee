-- Deterministic 16x16 grid map with BFS shortest-path solver for game_arena.
local M = {}

local W, H = 16, 16
local DIRS = { { 1, 0 }, { -1, 0 }, { 0, 1 }, { 0, -1 } }

local Grid = {}
Grid.__index = Grid

local function key(x, y)
    return (y - 1) * W + x
end

function M.new()
    local blocked = {}
    -- Deterministic obstacle pillars creating corridors.
    for y = 4, 13 do
        if y ~= 8 and y ~= 9 then
            blocked[key(6, y)] = true
            blocked[key(11, y)] = true
        end
    end
    for x = 7, 10 do
        if x ~= 8 then
            blocked[key(x, 5)] = true
            blocked[key(x, 12)] = true
        end
    end
    return setmetatable({ w = W, h = H, blocked = blocked }, Grid)
end

function Grid:passable(x, y)
    return x >= 1 and x <= self.w and y >= 1 and y <= self.h and not self.blocked[key(x, y)]
end

function Grid:next_step(sx, sy, gx, gy)
    if sx == gx and sy == gy then
        return sx, sy, 0
    end
    local start_k = key(sx, sy)
    local goal_k = key(gx, gy)
    local qx, qy = { sx }, { sy }
    local head, tail = 1, 1
    local parent = { [start_k] = -1 }
    local dist = { [start_k] = 0 }
    local found = false

    while head <= tail do
        local cx, cy = qx[head], qy[head]
        head = head + 1
        local ck = key(cx, cy)
        if ck == goal_k then
            found = true
            break
        end
        local cd = dist[ck]
        for i = 1, 4 do
            local nx, ny = cx + DIRS[i][1], cy + DIRS[i][2]
            if self:passable(nx, ny) then
                local nk = key(nx, ny)
                if not parent[nk] then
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
    local step_y = math.floor((cur - 1) / W) + 1
    local step_x = ((cur - 1) % W) + 1
    return step_x, step_y, dist[goal_k]
end

return M
