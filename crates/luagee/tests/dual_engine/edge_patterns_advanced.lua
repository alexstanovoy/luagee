-- expect: ok
-- contract: in_contract
-- Advanced Lua pattern semantics: nested captures, position captures, backreferences, %f frontier,
-- %b balanced delimiters, empty matches across find/match/gsub/gmatch, and error handling.

-- 1. Nested captures & position captures.
local s = "item[abc123]end"
local full, p1, letters, digits, p2 = string.match(s, "()%[((%a+)(%d+))%]()")
assert(full == 5 and p1 == "abc123" and letters == "abc" and digits == "123" and p2 == 13)

-- 2. Backreferences %1..%9 including empty capture backreference.
local q1, body1 = string.match([[say 'hello world' now]], "(['\"])(.-)%1")
assert(q1 == "'" and body1 == "hello world")
local a, b, c = string.match("abccba", "(%a)(%a)(%a)%3%2%1")
assert(a == "a" and b == "b" and c == "c")
local e1 = string.match("xyz", "(a*)%1x")
assert(e1 == "")

-- 3. Frontier patterns %f[set] for word-boundary extraction & camel-case splitting.
local words = {}
for w in string.gmatch("the quick-brown fox_123!", "%f[%w]%w+%f[%W]") do
    words[#words + 1] = w
end
assert(table.concat(words, "|") == "the|quick|brown|fox|123")

local camel = {}
for part in string.gmatch("parseHttpHeaderV2", "%f[%u]%u%l*%d*") do
    camel[#camel + 1] = part
end
assert(table.concat(camel, "-") == "Http-Header-V2")

-- 4. Balanced delimiters %bxy (nested parentheses and brackets).
local bal = {}
for expr in string.gmatch("f(a, g(1, (2+3)), h()) + k(9)", "%b()") do
    bal[#bal + 1] = expr
end
assert(#bal == 2 and bal[1] == "(a, g(1, (2+3)), h())" and bal[2] == "(9)")

-- 5. Empty matches across find, match, gsub, gmatch.
local f1, f2 = string.find("abc", "")
assert(f1 == 1 and f2 == 0)
local g1, gn1 = string.gsub("ab", "", "|")
assert(g1 == "|a|b|" and gn1 == 3)
local g2, gn2 = string.gsub("", "", "X")
assert(g2 == "X" and gn2 == 1)
local g3, gn3 = string.gsub("aba", "b*", "-")
assert(g3 == "-a--a-" and gn3 == 4)

local gm_pos = {}
for p in string.gmatch("ab", "()") do
    gm_pos[#gm_pos + 1] = p
end
assert(table.concat(gm_pos, ",") == "1,2,3")

-- 6. Character classes & negated classes including %z (NUL byte).
local nul_s = "a\0b\0c"
local nul_rep, nul_n = string.gsub(nul_s, "%z", ":")
assert(nul_rep == "a:b:c" and nul_n == 2)
assert(string.match("12abFF!?", "%x+") == "12abFF")
assert(string.match("   \t\nhello", "%S+") == "hello")

-- 7. Pattern error handling parity via pcall.
local bad_patterns = {
    function() return string.find("abc", "(abc") end,         -- unfinished capture
    function() return string.find("abc", "(a))") end,         -- invalid pattern capture
    function() return string.find("abc", "(a)%2") end,        -- invalid capture index
    function() return string.find("abc", "%f") end,           -- missing '[' after '%f'
    function() return string.find("abc", "%b(") end,          -- malformed pattern (missing args to '%b')
    function() return string.find("abc", "[abc") end,         -- missing ']'
    function() return string.find("abc", "abc%") end,         -- malformed pattern (ends with '%')
    function() return string.find(string.rep("a", 40), string.rep("(a)", 33)) end, -- too many captures
}
for i, fn in ipairs(bad_patterns) do
    assert(not pcall(fn), "expected bad pattern #" .. i .. " to error")
end

print("edge_patterns_advanced", table.concat(words, ","), table.concat(camel, ","), g3, #bad_patterns)
