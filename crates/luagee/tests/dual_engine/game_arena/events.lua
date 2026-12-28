-- Deterministic priority event dispatcher module for game_arena.
local M = {}

local Bus = {}
Bus.__index = Bus

function M.new()
    return setmetatable({
        handlers = {},
        queue = {},
        dispatched = 0,
        checksum = 0,
    }, Bus)
end

function Bus:on(kind, priority, fn)
    local list = self.handlers[kind]
    if not list then
        list = {}
        self.handlers[kind] = list
    end
    local entry = { prio = priority, seq = #list + 1, fn = fn, active = true }
    list[#list + 1] = entry
    table.sort(list, function(a, b)
        if a.prio ~= b.prio then
            return a.prio > b.prio
        end
        return a.seq < b.seq
    end)
    return function()
        entry.active = false
    end
end

function Bus:emit(kind, payload)
    local q = self.queue
    q[#q + 1] = { kind = kind, payload = payload }
end

function Bus:drain()
    local processed = 0
    while #self.queue > 0 do
        local batch = self.queue
        self.queue = {}
        for i = 1, #batch do
            local ev = batch[i]
            local list = self.handlers[ev.kind]
            if list then
                for j = 1, #list do
                    local h = list[j]
                    if h.active then
                        local res = h.fn(ev.payload)
                        self.dispatched = self.dispatched + 1
                        if type(res) == "number" then
                            self.checksum = (self.checksum * 33 + res + self.dispatched) % 1000000007
                        end
                    end
                end
            end
            processed = processed + 1
        end
    end
    return processed
end

return M
