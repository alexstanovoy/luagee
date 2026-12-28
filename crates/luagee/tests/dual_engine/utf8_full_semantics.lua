-- expect: ok
-- contract: in_contract
-- Full utf8 library semantics, malformed UTF-8 rejection, scalar boundaries, offset(s, 0), and codepoint limits.

assert(type(utf8) == "table")
assert(type(utf8.charpattern) == "string")

-- Round-trip ASCII, 2-byte, 3-byte, 4-byte scalars including boundaries.
local cps = { 0, 1, 0x7F, 0x80, 0x7FF, 0x800, 0xD7FF, 0xE000, 0xFFFF, 0x10000, 0x10FFFF }
local s = utf8.char(unpack(cps))
assert(utf8.len(s) == #cps)
local back = { utf8.codepoint(s, 1, #s) }
assert(#back == #cps)
for i = 1, #cps do
    assert(back[i] == cps[i])
end

-- Out-of-range rejection in utf8.char (Lua 5.3 allows 0..=0x10FFFF including surrogates and truncates floats).
for _, bad in ipairs({ -1, 0x110000, 0 / 0, 1 / 0, -1 / 0 }) do
    assert(not pcall(utf8.char, bad), "expected utf8.char to reject " .. tostring(bad))
end
assert(utf8.char(65.9) == "A")
local sur = utf8.char(0xD800, 0xDFFF)
assert(utf8.len(sur) == 2)
local s1, s2 = utf8.codepoint(sur, 1, #sur)
assert(s1 == 0xD800 and s2 == 0xDFFF)

-- utf8.codes iteration and rejection of malformed bytes.
local collected = {}
for pos, cp in utf8.codes(s) do
    collected[#collected + 1] = pos .. ":" .. cp
end
assert(#collected == #cps)

local malformed = {
    "\128",           -- lone continuation
    "\192\128",       -- overlong 2-byte
    "\224\128\128",   -- overlong 3-byte
    "\244\144\128\128", -- > U+10FFFF
    "\240\144\128",   -- truncated 4-byte
}
for i, bad in ipairs(malformed) do
    local len, errpos = utf8.len(bad)
    assert(len == nil and errpos == 1, "malformed #" .. i)
    assert(not pcall(utf8.codepoint, bad, 1, #bad))
    local ok_c = pcall(function()
        for _ in utf8.codes(bad) do end
    end)
    assert(not ok_c)
end

-- utf8.offset edge cases including n == 0 on malformed continuation bytes.
local sample = "a\195\169\226\130\172\240\159\152\128z" -- a, é(2B), €(3B), 😀(4B), z
assert(utf8.len(sample) == 5)
assert(utf8.offset(sample, 1) == 1)
assert(utf8.offset(sample, 2) == 2)
assert(utf8.offset(sample, 3) == 4)
assert(utf8.offset(sample, 4) == 7)
assert(utf8.offset(sample, 5) == 11)
assert(utf8.offset(sample, 6) == 12)
assert(utf8.offset(sample, 7) == nil)
assert(utf8.offset(sample, -1) == 11)
assert(utf8.offset(sample, -5) == 1)
assert(utf8.offset(sample, -6) == nil)
assert(utf8.offset(sample, 0, 3) == 2)
assert(utf8.offset(sample, 0, 5) == 4)
assert(utf8.offset(sample, 0, 10) == 7)
assert(utf8.offset("\128\128\128", 0, 3) == 1)

-- Charpattern matching.
local matched = {}
for ch in string.gmatch(sample, utf8.charpattern) do
    matched[#matched + 1] = #ch
end
assert(table.concat(matched, ",") == "1,2,3,4,1")

-- Exact codepoint slice bounds.
local many = string.rep("x", 100)
local r = { utf8.codepoint(many, 1, 100) }
assert(#r == 100 and r[1] == 120 and r[100] == 120)

print("utf8_full_semantics", #collected, table.concat(matched, ","))
