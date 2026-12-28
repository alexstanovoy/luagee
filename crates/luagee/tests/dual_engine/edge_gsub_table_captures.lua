-- Regression: string.gsub with a table replacement must copy only the first capture (or whole match),
-- matching the interpreter's fuel and results for constant, dynamic, and coroutine-yielding patterns.

local L = ("a"):rep(16)
local M = ("b"):rep(800)
local s = (L .. "-" .. M .. ";"):rep(3)
local dyn_pat = table.concat({ "(%w+)", "-", "(%w+)" })

-- 1. Constant pattern + plain table (sync).
local r1, c1 = s:gsub("(%w+)-(%w+)", { [L] = "X" })
assert(r1 == "X;X;X;" and c1 == 3)

-- 2. Dynamic pattern + plain table (sync).
local r2, c2 = s:gsub(dyn_pat, { [L] = "Y" })
assert(r2 == "Y;Y;Y;" and c2 == 3)

-- 3. Dynamic pattern + __index metamethod (sync).
local mt_sync = {
    __index = function(_, k)
        return #k
    end,
}
local r3, c3 = s:gsub(dyn_pat, setmetatable({}, mt_sync))
assert(r3 == "16;16;16;" and c3 == 3)

-- 4. Constant pattern + __index metamethod inside coroutine (non-yielding).
local mt_co_noyield = {
    __index = function(_, k)
        if k == "!" then
            coroutine.yield()
        end
        return #k
    end,
}
local r4, c4 = coroutine.wrap(function()
    return s:gsub("(%w+)-(%w+)", setmetatable({}, mt_co_noyield))
end)()
assert(r4 == "16;16;16;" and c4 == 3)

-- 5. Constant pattern + __index metamethod inside coroutine (yielding on every match).
local mt_co_yield = {
    __index = function(_, k)
        coroutine.yield(#k)
        return tostring(#k)
    end,
}
local co5 = coroutine.wrap(function()
    return s:gsub("(%w+)-(%w+)", setmetatable({}, mt_co_yield))
end)
assert(co5() == 16 and co5() == 16 and co5() == 16)
local r5, c5 = co5()
assert(r5 == "16;16;16;" and c5 == 3)

-- 6. Dynamic pattern + __index metamethod inside coroutine (yielding on every match).
local co6 = coroutine.wrap(function()
    return s:gsub(dyn_pat, setmetatable({}, mt_co_yield))
end)
assert(co6() == 16 and co6() == 16 and co6() == 16)
local r6, c6 = co6()
assert(r6 == "16;16;16;" and c6 == 3)

-- 7. Position first capture with large unused second capture (both sync dynamic and coroutine).
local pos_pat = table.concat({ "()", "(%w+)", "-", "(%w+)" })
local mt_pos = {
    __index = function(_, k)
        return "P" .. tostring(k)
    end,
}
local r7, c7 = s:gsub(pos_pat, setmetatable({}, mt_pos))
local co7 = coroutine.wrap(function()
    return s:gsub("()(%w+)-(%w+)", setmetatable({}, {
        __index = function(_, k)
            coroutine.yield(k)
            return "P" .. tostring(k)
        end,
    }))
end)
local y1, y2, y3 = co7(), co7(), co7()
local r7c, c7c = co7()
assert(r7 == r7c and c7 == 3 and c7c == 3 and y1 == 1 and y2 > y1 and y3 > y2)

-- 8. Zero-capture pattern looks up whole match.
local short = "ab cd ef"
local co8 = coroutine.wrap(function()
    return short:gsub("%w+", setmetatable({ ab = "1", ef = "3" }, {
        __index = function(_, k)
            coroutine.yield(k)
            return k:upper()
        end,
    }))
end)
assert(co8() == "cd")
local r8, c8 = co8()
assert(r8 == "1 CD 3" and c8 == 3)

print("EDGE_GSUB_TABLE_CAPTURES_OK", c1, c2, c3, c4, c5, c6, c7, c8, r7, r8)
