-- expect: ok
-- contract: in_contract
-- Security regressions: gsub unclosed capture, __call chains, arith string coercion, ipairs i64::MAX,
-- large stack levels, tailcall metamethod error attribution, invalid next key, captured locals, and
-- buffer relocation / 1-byte decode bounds.

-- 1. Unclosed capture errors when referenced.
for _, fn in ipairs({
    function() return string.gsub("abc", "(a", "%1") end,
    function() return string.gsub("abc", "(a", function(x) return x end) end,
    function() return string.gsub("abc", "(a", {}) end,
}) do
    local ok, err = pcall(fn)
    assert(not ok and tostring(err):find("unfinished capture", 1, true) ~= nil, tostring(err))
end

-- 2. Chained __call over many arguments.
local pack = {}
for i = 1, 128 do pack[i] = i end
local fn = function(...) return select("#", ...) end
for _ = 1, 20 do
    local prev = fn
    fn = setmetatable({}, { __call = prev })
end
assert(fn(unpack(pack)) == 148)

-- 3. Arith metamethod with long padded numeric string on left operand.
local padded = string.rep(" ", 4000) .. "1"
local add_t = setmetatable({}, { __add = function() return 42 end })
assert((padded + add_t) == 42)

-- 4. ipairs_step does not overflow at i64::MAX.
local step = ipairs({})
local wrap_t = { [-9223372036854775808] = "WRAPPED" }
assert(step(wrap_t, math.huge) == nil)
assert(step(wrap_t, 2 ^ 63) == nil)

-- 5. Large level arguments (> 2^32) do not wrap or panic.
local big = 4294967297
assert(not pcall(getfenv, big))
assert(debug.getinfo(big) == nil)
assert(type(debug.traceback("msg", big)) == "string")
local ok_err, err_big = pcall(error, "hi", big)
assert(not ok_err and err_big == "hi")

-- 6. Tailcall inside metamethod preserves caller frame attribution on error.
local function inner_err()
    error("boom", 2)
end
local mm_obj = setmetatable({}, {
    __add = function()
        return inner_err()
    end,
})
local ok_mm, err_mm = pcall(function() return mm_obj + 1 end)
assert(not ok_mm and tostring(err_mm):find("security_gsub_and_patterns.lua:", 1, true) ~= nil)

-- 7. next() invalid key error and captured locals in loop.
local nt = { a = 1 }
local ok_nx, err_nx = pcall(next, nt, "missing")
assert(not ok_nx and tostring(err_nx):find("invalid key", 1, true) ~= nil)
local cap_sum = 0
for i = 1, 50 do
    local a, b, c, d = i, i + 1, i + 2, i + 3
    if false then
        local _ = function() return a + b + c + d end
    end
    cap_sum = cap_sum + a + b + c + d
end

-- 8. Buffer 1-byte decode on large string and in-place compaction.
local buffer = require("string.buffer")
local zeros = string.rep("\0", 65536)
local b_cow = buffer.new():set(zeros)
local b_own = buffer.new():put(zeros)
local dec_hits = 0
for _ = 1, 100 do
    local ok_d = pcall(buffer.decode, zeros)
    if not ok_d then dec_hits = dec_hits + 1 end
    if b_cow:decode() == nil then dec_hits = dec_hits + 1 end
    if b_own:decode() == nil then dec_hits = dec_hits + 1 end
end
local b_rel = buffer.new()
local chunk = string.rep("x", 1024)
for _ = 1, 64 do b_rel:put(chunk) end
for _ = 1, 8 do
    b_rel:skip(16384)
    b_rel:put("y")
    b_rel:put(string.rep("z", 16383))
end

print("security_gsub_and_patterns", cap_sum, dec_hits, #b_rel)
