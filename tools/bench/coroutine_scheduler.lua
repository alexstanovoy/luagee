-- Cooperative coroutine scheduler: round-robin worker pool yielding structured payloads through pcall & metamethods.
local resume, yield, status = coroutine.resume, coroutine.yield, coroutine.status

local TaskMt = {
    __call = function(self, step)
        self.acc = (self.acc * 5 + step + self.id) % 65521
        return yield(self.acc, self.tag)
    end,
}

local function make_worker(id, cycles)
    return coroutine.create(function(seed)
        local state = setmetatable({ id = id, acc = seed, tag = "w" .. id }, TaskMt)
        local sum = 0
        for step = 1, cycles do
            local ok, next_val = pcall(state, step)
            assert(ok)
            sum = (sum + next_val) % 1000000007
        end
        return sum
    end)
end

local POOL = 12
local workers = {}
for i = 1, POOL do
    workers[i] = make_worker(i, 60)
end

local digest = 0
local completed = 0
local feed = 17

for tick = 1, 6000 do
    local idx = ((tick - 1) % POOL) + 1
    local co = workers[idx]
    local ok, val, tag = resume(co, feed)
    assert(ok, val)
    if status(co) == "dead" then
        completed = completed + 1
        digest = (digest * 31 + val + completed) % 1000000007
        workers[idx] = make_worker(idx, 60)
        feed = (val + tick) % 65521
    else
        digest = (digest + val + #tag) % 1000000007
        feed = (val * 3 + idx) % 65521
    end
end

print(digest, completed)
