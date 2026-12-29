-- expect: ok
-- contract: in_contract

local buffer = require("string.buffer")

-- 1. buf:put(obj) when __tostring returns another string.buffer or self.
do
    local src = buffer.new():put("hello-buf")
    local dst = buffer.new()
    local wrap_other = setmetatable({}, {
        __tostring = function()
            return src
        end,
    })
    dst:put(wrap_other)
    assert(tostring(dst) == "hello-buf", "expected hello-buf, got " .. tostring(dst))
    assert(tostring(src) == "hello-buf")

    -- Multi-arg put path (bypasses single-arg buffer_put fast path)
    local dst2 = buffer.new()
    dst2:put("pre:", wrap_other, ":post")
    assert(tostring(dst2) == "pre:hello-buf:post", "got " .. tostring(dst2))

    -- Returning the destination buffer itself must raise "cannot put buffer into itself".
    local wrap_self = setmetatable({}, {
        __tostring = function()
            return dst
        end,
    })
    local ok_self, err_self = pcall(function()
        return dst:put(wrap_self)
    end)
    assert(not ok_self, "expected self-put error")
    assert(string.find(tostring(err_self), "cannot put buffer into itself", 1, true),
        "unexpected self-put err: " .. tostring(err_self))

    -- Returning a non-string/number/buffer from __tostring still errors with the returned type name.
    local wrap_bad = setmetatable({}, {
        __tostring = function()
            return true
        end,
    })
    local ok_bad, err_bad = pcall(function()
        return dst:put(wrap_bad)
    end)
    assert(not ok_bad and string.find(tostring(err_bad), "got boolean", 1, true),
        "unexpected bad-put err: " .. tostring(err_bad))

    print("sec1", tostring(dst), tostring(dst2), ok_self, ok_bad)
end

-- 2. buffer __concat with non-callable __concat on other operand (location + fuel parity)
--    and recursive buf .. obj hitting MAX_C_DEPTH at the exact same recursion count.
do
    local b = buffer.new():put("ab")
    local bad_right = setmetatable({}, { __concat = 123 })
    local ok_r, err_r = pcall(function()
        return b .. bad_right
    end)
    assert(not ok_r)
    assert(string.find(tostring(err_r), "edge_string_buffer_parity.lua:", 1, true),
        "missing file:line on buf .. bad_right: " .. tostring(err_r))
    assert(string.find(tostring(err_r), "attempt to call a number value", 1, true),
        "unexpected err_r: " .. tostring(err_r))

    local bad_left = setmetatable({}, { __concat = false })
    local ok_l, err_l = pcall(function()
        return bad_left .. b
    end)
    assert(not ok_l)
    assert(string.find(tostring(err_l), "edge_string_buffer_parity.lua:", 1, true),
        "missing file:line on bad_left .. buf: " .. tostring(err_l))
    assert(string.find(tostring(err_l), "attempt to call a boolean value", 1, true),
        "unexpected err_l: " .. tostring(err_l))

    -- Recursive buf .. rec increments C depth by 2 per level (buffer __concat native + Lua handler).
    -- Count exact recursion depth before C stack overflow so any C-depth mismatch diverges immediately.
    local hits = 0
    local rec
    rec = setmetatable({}, {
        __concat = function(lhs, rhs)
            hits = hits + 1
            return lhs .. rhs
        end,
    })
    local ok_rec, err_rec = pcall(function()
        return b .. rec
    end)
    assert(not ok_rec and string.find(tostring(err_rec), "C stack overflow", 1, true),
        "expected C stack overflow on recursive buf .. rec, got: " .. tostring(ok_rec) .. " " .. tostring(err_rec))

    print("sec2", ok_r, ok_l, ok_rec, hits)
end

-- 3. buffer.decode / buf:decode must reject nil and NaN table keys BEFORE decoding their values
--    (both error message on malformed/bad-tag value bytes and exact fuel on valid value bytes).
do
    -- Wire format: TAG_TABLE|1 (0x09 = hash-only table), nhash=1 (0x01), key=TAG_NIL (0x00), value=bad tag (0x03)
    local ok_nil_bad, err_nil_bad = pcall(buffer.decode, "\x09\x01\x00\x03")
    assert(not ok_nil_bad and string.find(tostring(err_nil_bad), "table index is nil", 1, true),
        "expected table index is nil before bad value tag, got: " .. tostring(err_nil_bad))

    -- Valid value after nil key (checks exact fuel: value must not be decoded/copied).
    local ok_nil_val, err_nil_val = pcall(buffer.decode, "\x09\x01\x00\x40" .. string.rep("x", 32))
    assert(not ok_nil_val and string.find(tostring(err_nil_val), "table index is nil", 1, true),
        "expected table index is nil, got: " .. tostring(err_nil_val))

    -- Wire format: hash-only table, nhash=1, key=TAG_NUM(0x07) + quiet NaN LE bytes, value=bad tag (0x03)
    local nan_payload = "\x09\x01\x07\x00\x00\x00\x00\x00\x00\xf8\x7f\x03"
    local ok_nan_bad, err_nan_bad = pcall(buffer.decode, nan_payload)
    assert(not ok_nan_bad and string.find(tostring(err_nan_bad), "table index is NaN", 1, true),
        "expected table index is NaN before bad value tag, got: " .. tostring(err_nan_bad))

    -- Valid long string value after NaN key (checks exact fuel parity).
    local nan_val_payload = "\x09\x01\x07\x00\x00\x00\x00\x00\x00\xf8\x7f\x40" .. string.rep("y", 32)
    local ok_nan_val, err_nan_val = pcall(buffer.decode, nan_val_payload)
    assert(not ok_nan_val and string.find(tostring(err_nan_val), "table index is NaN", 1, true),
        "expected table index is NaN, got: " .. tostring(err_nan_val))

    -- Same via buf:decode() method, verifying buffer read cursor stays untouched on error.
    local b = buffer.new():put(nan_payload)
    local ok_m, err_m = pcall(function()
        return b:decode()
    end)
    assert(not ok_m and string.find(tostring(err_m), "table index is NaN", 1, true))
    assert(#b == #nan_payload)

    print("sec3", ok_nil_bad, ok_nil_val, ok_nan_bad, ok_nan_val, ok_m, #b)
end

-- 4. buf:encode on a nested table with whitelisted metatable rolling back cleanly on depth error.
do
    local mt = { tag = "m" }
    local b = buffer.new({ metatable = { mt } }):put("prefix:")
    local deep = setmetatable({ 1, 2, 3 }, mt)
    local cur = deep
    for _ = 1, 105 do
        local nxt = {}
        cur[1] = nxt
        cur = nxt
    end
    local ok_deep, err_deep = pcall(function()
        return b:encode(deep)
    end)
    assert(not ok_deep and string.find(tostring(err_deep), "too deep to serialize", 1, true),
        "unexpected deep err: " .. tostring(err_deep))
    assert(tostring(b) == "prefix:", "rollback corrupted buffer: " .. tostring(b))
    print("sec4", ok_deep, tostring(b))
end
