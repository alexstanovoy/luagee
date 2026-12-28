-- expect: ok
-- contract: in_contract
-- LuaJIT 2.1 string.buffer API, wire encoding/decoding, streaming, dict/metatable, and error hardening.

local buffer = require("string.buffer")
assert(type(buffer.new) == "function")
assert(type(buffer.encode) == "function")
assert(type(buffer.decode) == "function")

-- 1. put / putf / get / skip / set / reset / free / tostring / len / concat.
local b = buffer.new()
assert(#b == 0 and tostring(b) == "")
b:put("hello", " ", 42, "!")
assert(#b == 9 and tostring(b) == "hello 42!")
assert(b:get(5) == "hello")
assert(#b == 4)
b:skip(1)
assert(b:get(2, 1) == "42")
assert(#b == 0)

b:putf("%s=%04d", "id", 7)
assert(tostring(b) == "id=0007")
local b2 = buffer.new():put("prefix:")
assert((b2 .. b) == "prefix:id=0007")
assert(("A:" .. b) == "A:id=0007")
assert((b .. ":Z") == "id=0007:Z")

-- Copy-on-write set() and mutating put().
b:set("readonly_view")
assert(#b == 13 and b:get(8) == "readonly")
b:put("_more")
assert(tostring(b) == "_view_more")
b:reset()
assert(#b == 0)
b:put("reused"):free()
assert(#b == 0)

-- 2. Encode / decode round-trip across primitives, nested tables, holes, and deleted keys.
local payload = {
    10, 20, 30,
    flag_t = true,
    flag_f = false,
    neg_zero = -0.0,
    pi = 3.141592653589793,
    text = "alpha\0beta",
    nested = { a = 1, b = { 2, 3, c = "end" } },
}
payload.dead = "gone"
payload.dead = nil
local wire = buffer.encode(payload)
local back = buffer.decode(wire)
assert(back[1] == 10 and back[2] == 20 and back[3] == 30)
assert(back.flag_t == true and back.flag_f == false)
assert(back.pi == 3.141592653589793 and back.text == "alpha\0beta")
assert(back.dead == nil and back.nested.a == 1 and back.nested.b[2] == 3 and back.nested.b.c == "end")

-- Streaming multiple encoded values in one buffer.
local sb = buffer.new()
sb:encode("first"):encode({ 1, 2, 3 }):encode(false):encode(nil):encode(99.5)
local v1 = sb:decode()
local v2 = sb:decode()
local v3 = sb:decode()
local v4 = sb:decode()
local v5 = sb:decode()
assert(v1 == "first" and v2[3] == 3 and v3 == false and v4 == nil and v5 == 99.5 and #sb == 0)

-- 3. Dictionary & metatable whitelist encoding/decoding.
local dict = { "kind", "entity", "position", "velocity" }
local mt = { kind = "vec" }
local eb = buffer.new({ dict = dict, metatable = { mt } })
local db = buffer.new({ dict = dict, metatable = { mt } })
local obj = setmetatable({ kind = "entity", position = { 1, 2 }, velocity = { 3, 4 } }, mt)
local encoded_dict = eb:encode(obj):get()
local decoded_dict = db:set(encoded_dict):decode()
assert(getmetatable(decoded_dict) == mt)
assert(decoded_dict.kind == "entity" and decoded_dict.position[2] == 2 and decoded_dict.velocity[1] == 3)

-- 4. Cyclic tables, deep tables, functions, and corrupt wire streams error cleanly.
local cyc = {}
cyc.self = cyc
assert(not pcall(buffer.encode, cyc))
assert(not pcall(buffer.encode, function() end))
assert(not pcall(buffer.decode, ""))
assert(not pcall(buffer.decode, "\255\255\255"))
assert(not pcall(buffer.decode, "\032abc")) -- truncated string tag

print("string_buffer_full_api", #wire, #encoded_dict, decoded_dict.kind)
