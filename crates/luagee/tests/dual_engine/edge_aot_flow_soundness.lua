-- expect: ok
-- contract: in_contract

local buffer = require("string.buffer")

-- 1. Flow::evaluate must not constant-fold string.format("%p", ...) in EVAL_PROGRAM,
--    where heap-string arena indices differ from the real program VM.
do
    local pad1 = "padding_long_heap_string_one_for_arena_offset"
    local pad2 = "padding_long_heap_string_two_for_arena_offset"
    local pad3 = "padding_long_heap_string_three_for_arena_offset"
    local s = "target_long_heap_string_for_pointer_format_identity"
    local p_const = string.format("%p", s)
    local p_padded = string.format("%24p", s)
    local fmts = { "%p", "%s" }
    local p_dyn = string.format(fmts[1], s)
    assert(#pad1 + #pad2 + #pad3 > 0)
    assert(p_const == p_dyn, "constant-folded %p diverged: " .. p_const .. " ~= " .. p_dyn)
    assert(string.find(p_padded, p_dyn, 1, true) ~= nil,
        "padded %24p diverged: " .. p_padded .. " vs " .. p_dyn)
    -- Escaped %%p is literal text and still formats normally.
    assert(string.format("%%p=%s", "ok") == "%p=ok")
    print("sec1", p_const == p_dyn, #p_padded >= #p_dyn, string.format("%%p=%s", "ok"))
end

-- 2. Direct call to buffer.__concat(buf, obj) and buffer.__concat(obj, buf)
--    must model obj's __concat metamethod (reachability, side effects, return type).
do
    local hits = 0
    local obj = setmetatable({}, {
        __concat = function(lhs, rhs)
            hits = hits + 1
            return hits * 10 + (type(lhs) == "userdata" and 1 or 2)
        end,
    })
    local b = buffer.new():put("hi")
    local r1 = b.__concat(b, obj)
    local r2 = b.__concat(obj, b)
    assert(hits == 2, "expected 2 __concat hits, got " .. tostring(hits))
    assert(type(r1) == "number" and r1 == 11, "unexpected r1: " .. type(r1) .. " " .. tostring(r1))
    assert(type(r2) == "number" and r2 == 22, "unexpected r2: " .. type(r2) .. " " .. tostring(r2))
    print("sec2", hits, r1, r2)
end
