-- expect: ok
-- contract: in_contract
-- string.buffer boundary coverage: put/putf/get/skip/set/reset/free, COW writes, __len/__concat/__tostring,
-- dict & metatable whitelist encode/decode, 0-based/1-based tables, special floats, cycles, and corrupt inputs.

local buffer = require("string.buffer")

-- 1. Basic put / putf / get / skip / reset / free / concat / len.
local b = buffer.new(16)
assert(#b == 0 and tostring(b) == "" and b:get() == "")
b:put("hello", " ", 42):putf(" [%04x]", 255)
assert(#b == 15 and tostring(b) == "hello 42 [00ff]")
assert(("pre:" .. b .. ":post") == "pre:hello 42 [00ff]:post")

local p1, p2, p3 = b:get(5, 1, 2)
assert(p1 == "hello" and p2 == " " and p3 == "42")
assert(#b == 7)
b:skip(2)
assert(tostring(b) == "00ff]")
b:skip(100) -- clamped to empty
assert(#b == 0 and b:get() == "")

b:put("abc"):reset()
assert(#b == 0)
b:put("xyz"):free()
assert(#b == 0 and tostring(b) == "")

-- 2. COW set() + copy-on-write mutation via put() + buffer-to-buffer put().
local src = "0123456789abcdef"
local b_cow = buffer.new():set(src)
assert(#b_cow == 16 and b_cow:get(4) == "0123" and #b_cow == 12)
b_cow:put("!") -- promotes COW -> Owned
assert(tostring(b_cow) == "456789abcdef!")

local b2 = buffer.new():put("TOP:"):put(b_cow)
assert(tostring(b2) == "TOP:456789abcdef!")

-- 3. Wire format encode / decode edge cases: primitives, special floats, 0-based & mixed tables.
local edge_vals = {
    nil,
    true,
    false,
    0,
    -0.0,
    1,
    -1,
    2147483647,
    -2147483648,
    math.huge,
    -math.huge,
    "",
    "short",
    string.rep("L", 512),
}
for i = 1, #edge_vals do
    local enc = buffer.encode(edge_vals[i])
    local dec = buffer.decode(enc)
    assert(dec == edge_vals[i], "mismatch at idx " .. i)
end
local nan_dec = buffer.decode(buffer.encode(0 / 0))
assert(nan_dec ~= nan_dec)

local zero_based = { [0] = "z0", [1] = "z1", [2] = "z2", tag = "mix", nested = { a = { 1, 2 }, b = true } }
local zdec = buffer.decode(buffer.encode(zero_based))
assert(zdec[0] == "z0" and zdec[1] == "z1" and zdec[2] == "z2" and zdec.tag == "mix" and zdec.nested.a[2] == 2 and zdec.nested.b == true)

-- 4. String dict compression and metatable whitelist.
local dict = { "entity_id", "position", "velocity", "inventory" }
local vec_mt = { __index = { norm2 = function(self) return self.x * self.x + self.y * self.y end } }
local enc_b = buffer.new({ dict = dict, metatable = { vec_mt } })
local dec_b = buffer.new({ dict = dict, metatable = { vec_mt } })

local payload = {
    entity_id = 42,
    position = setmetatable({ x = 3, y = 4 }, vec_mt),
    velocity = setmetatable({ x = 1, y = -2 }, vec_mt),
    inventory = { "sword", "shield" },
}
enc_b:encode(payload)
local wire_len = #enc_b
dec_b:set(enc_b:get())
local out = dec_b:decode()
assert(out.entity_id == 42 and out.position:norm2() == 25 and out.velocity:norm2() == 5 and out.inventory[2] == "shield")

-- Unlisted metatable is stripped on encode; decoding a tagged metatable without whitelist errors.
local secret_mt = {}
local stripped = dec_b:reset():set(enc_b:reset():encode(setmetatable({ 7 }, secret_mt)):get()):decode()
assert(stripped[1] == 7 and getmetatable(stripped) == nil)
local mt_wire = enc_b:reset():encode(setmetatable({ x = 1, y = 2 }, vec_mt)):get()
assert(not pcall(buffer.decode, mt_wire))

-- 5. Cycle rejection, unserializable types, and truncated/corrupt wire rejection.
local cyc = {}
cyc.self = cyc
assert(not pcall(buffer.encode, cyc))
assert(not pcall(buffer.encode, function() end))
assert(not pcall(buffer.encode, coroutine.create(function() end)))

local ok_trunc = pcall(buffer.decode, "\255")
assert(not ok_trunc)
local ok_empty = pcall(buffer.decode, "")
assert(not ok_empty)
-- Streaming multi-value encode/decode in one buffer.
local sb = buffer.new()
sb:encode(10):encode("two"):encode({ 3, 4 })
local v1 = sb:decode()
local v2 = sb:decode()
local v3 = sb:decode()
assert(v1 == 10 and v2 == "two" and v3[1] == 3 and v3[2] == 4 and #sb == 0)

-- Protected metatable on buffer userdata.
assert(getmetatable(sb) == "buffer")

print("edge_string_buffer_boundaries", wire_len, out.position:norm2(), v1, v2)
