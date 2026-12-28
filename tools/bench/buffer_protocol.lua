-- Framed binary packet protocol over string.buffer with dictionary interning and metatable whitelist.
local buffer = require("string.buffer")

local dict = { "seq", "kind", "entity", "pos", "vel", "hp", "flags", "delta", "items", "ack" }
local Vec = {}
Vec.__index = Vec
function Vec:mag2()
    return self.x * self.x + self.y * self.y
end

local enc = buffer.new(512, { dict = dict, metatable = { Vec } })
local dec = buffer.new(512, { dict = dict, metatable = { Vec } })
local frame = buffer.new(512)

local checksum = 0
local total_bytes = 0

for seq = 1, 20000 do
    local packet = {
        seq = seq,
        kind = (seq % 2 == 0) and "delta" or "ack",
        entity = (seq * 7) % 1024,
        pos = setmetatable({ x = (seq * 13) % 500, y = (seq * 17) % 500 }, Vec),
        vel = setmetatable({ x = (seq % 9) - 4, y = ((seq * 3) % 9) - 4 }, Vec),
        hp = 20 + (seq * 11) % 80,
        flags = (seq % 3) == 0,
        items = { seq % 16, (seq + 5) % 16, (seq + 11) % 16 },
    }

    enc:reset():encode(packet)
    local payload_len = #enc
    frame:reset():putf("PKT:%04d:", payload_len):put(enc)
    total_bytes = total_bytes + #frame

    local hdr = frame:get(9)
    assert(#hdr == 9)
    dec:reset():set(frame:get())
    local out = dec:decode()
    checksum = (checksum * 17 + out.seq + out.entity + out.pos:mag2() + out.vel:mag2() + out.hp + out.items[3]) % 1000000007
end

print(checksum, total_bytes)
