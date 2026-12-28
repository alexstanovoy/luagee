-- expect: ok
-- contract: observes_gc
-- FAF-style multi-inheritance class hierarchy, metatable state machine (ChangeState),
-- weak-value TrashBag teardown, and weak-key ephemeron cache simulation.

local function Class(...)
    local bases = { ... }
    local cls = {}
    cls.__index = cls
    if #bases == 1 then
        setmetatable(cls, { __index = bases[1] })
    elseif #bases > 1 then
        setmetatable(cls, {
            __index = function(_, k)
                for i = 1, #bases do
                    local v = bases[i][k]
                    if v ~= nil then return v end
                end
            end,
        })
    end
    function cls:New(o)
        o = o or {}
        setmetatable(o, self)
        return o
    end
    return cls
end

local function TrashBag()
    return setmetatable({}, { __mode = "v" })
end

local Entity = Class()
function Entity:Init(id)
    self.id = id
    self.hp = 100
    self.trash = TrashBag()
    self.state = "Idle"
    return self
end
function Entity:Damage(n)
    self.hp = self.hp - n
    if self.hp <= 0 then
        self.hp = 0
        self.state = "Dead"
    end
end

local Mobile = Class(Entity)
function Mobile:Move(dx, dy)
    self.x = (self.x or 0) + dx
    self.y = (self.y or 0) + dy
end

local Armed = Class(Entity)
function Armed:Fire(target)
    target:Damage(15)
end

local Tank = Class(Mobile, Armed)
local States = {
    Idle = { Step = function(self) self:Move(1, 0) end },
    Attack = { Step = function(self, target) self:Fire(target) end },
    Dead = { Step = function() end },
}
function Tank:ChangeState(name)
    self.state = name
end
function Tank:Tick(target)
    States[self.state].Step(self, target)
end

local cache = setmetatable({}, { __mode = "k" })
local units = {}
for i = 1, 24 do
    local u = Tank:New():Init(i)
    u.trash[1] = { transient = i }
    cache[u] = { score = i * 3 }
    units[i] = u
end

for tick = 1, 10 do
    for i = 1, #units do
        local u = units[i]
        if u.state ~= "Dead" then
            if (tick + i) % 3 == 0 then
                u:ChangeState("Attack")
            else
                u:ChangeState("Idle")
            end
            u:Tick(units[(i % #units) + 1])
        end
    end
    if tick == 5 then
        collectgarbage("collect")
    end
end

collectgarbage("collect")
local total_hp, total_x, total_score, trash_left = 0, 0, 0, 0
for i = 1, #units do
    local u = units[i]
    total_hp = total_hp + u.hp
    total_x = total_x + (u.x or 0)
    total_score = total_score + (cache[u] and cache[u].score or 0)
    if u.trash[1] ~= nil then trash_left = trash_left + 1 end
end
assert(trash_left == 0)
print("faf_patterns_sim", total_hp, total_x, total_score, trash_left)
