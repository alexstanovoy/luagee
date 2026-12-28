-- expect: ok
-- contract: in_contract
-- Compiler, parser, syntax edge cases, and pcall/xpcall stack-overflow catching.

-- 1. Compiler rejects >= 255 multi-assign targets from multi-valued expressions without overflow.
local bad_cases = {
    string.rep("a,", 254) .. "a = f()",
    string.rep("a,", 255) .. "a = f()",
    string.rep("a,", 254) .. "a = ...",
    "local x; " .. string.rep("a,", 249) .. "a = f()",
}
for i, src in ipairs(bad_cases) do
    local fn, err = loadstring(src)
    assert(fn == nil and tostring(err):find("too complex", 1, true) ~= nil, "case " .. i)
end

-- 2. Flat field chain and flat call chain reuse registers and preserve multi-results.
local root = {}
local cur = root
for i = 1, 40 do
    cur.next = { v = i }
    cur = cur.next
end
local chain = "local x = ...; return x" .. string.rep(".next", 40) .. ".v"
assert(assert(loadstring(chain))(root) == 40)

local function step(n)
    return n + 1, n + 2
end
local function mk(n)
    return function() return step(n) end
end
local f = mk(10)
local a, b = f()
assert(a == 11 and b == 12)

-- 3. Mixed suffix chain preserves receiver and argument evaluation order.
local log = {}
local function rec(tag, val)
    log[#log + 1] = tag
    return val
end
local obj
obj = {
    m = function(self, x)
        log[#log + 1] = "m:" .. x
        return self
    end,
    sub = function(x)
        log[#log + 1] = "sub:" .. x
        return obj
    end,
}
obj:m(rec("a", 1)).sub(rec("b", 2)):m(rec("c", 3))
assert(table.concat(log, ",") == "a,m:1,b,sub:2,c,m:3")

-- 4. Unicode escape and hex float exponent bounds.
assert(assert(loadstring("return '\\u{0}\\u{7f}\\u{80}\\u{10ffff}'"))() == "\0\127\194\128\244\143\191\191")
assert(loadstring("return '\\u{110000}'") == nil)
assert(assert(loadstring("return 0x1p10, 0x1.8p-1"))() == 1024)

-- 5. pcall and xpcall catch stack overflow in ordinary and tail position.
local function overflow()
    return 1 + overflow()
end
local function tail_entry()
    return overflow()
end
local ok1, e1 = pcall(overflow)
local ok2, e2 = pcall(tail_entry)
local ok3, e3 = xpcall(overflow, tostring)
local ok4, e4 = xpcall(tail_entry, tostring)
local ok5, e5 = xpcall(overflow, function(e) return "xp:" .. tostring(e) end)
local ok6, e6 = xpcall(tail_entry, function(e) return "xp:" .. tostring(e) end)
assert(not ok1 and tostring(e1):find("stack overflow", 1, true) ~= nil)
assert(not ok2 and tostring(e2):find("stack overflow", 1, true) ~= nil)
assert(not ok3 and tostring(e3):find("stack overflow", 1, true) ~= nil)
assert(not ok4 and tostring(e4):find("stack overflow", 1, true) ~= nil)
assert(not ok5 and e5 == "error in error handling")
assert(not ok6 and e6 == "error in error handling")

print("security_compiler_and_syntax", table.concat(log, ","))
