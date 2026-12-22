-- Loops that hold the items of tables: aliases, holes, appends, keys of the hash part, errors, collections.
local function show(name, t)
    local parts = {}
    for k, v in pairs(t) do parts[#parts + 1] = tostring(k) .. "=" .. tostring(v) end
    print(name, #t, table.concat(parts, " "))
end
local function range(n) local t = {} for i = 1, n do t[i] = i end return t end

-- Two names for one table.
local function shift(a, b, n) for i = 1, n do b[i + 1] = a[i] end end
local t = range(20); shift(t, t, 20); show("alias", t)
local function both(a, b, n) local s = 0 for i = 1, n do a[i] = i * 2; s = s + b[i]; b[n + i] = s end return s end
local u = range(18); print("sum", both(u, u, 18)); show("alias append", u)
local function three(a, b, c, n) for i = 1, n do a[#a + 1] = i; b[#b + 1] = -i; c[#c + 1] = a[#a] + b[#b] end end
local x, y = {}, {}; three(x, y, x, 20); show("three x", x); show("three y", y)
local z = {}; three(z, z, z, 17); show("three same", z)

-- Holes and borders.
local function dig(t, n) for i = 1, n do if i % 3 == 0 then t[i] = nil end end end
local h = range(20); dig(h, 20); show("holes", h)
local function drop(t, n) for i = n, 1, -1 do t[i] = nil; if #t ~= i - 1 then return i, #t end end return "all", #t end
print("drop", drop(range(40), 40))

-- Keys of the hash part: filled downwards, from zero, far away, fractions, negative.
local function down(n) local t = {} for i = n, 1, -1 do t[i] = i end return t end
show("down", down(20))
local function zero(n) local t = {} for i = 0, n do t[i] = i * i end local s = 0 for i = 0, n do s = s + t[i] end return t, s end
local z0, s0 = zero(20); show("zero", z0); print("zero sum", s0)
local function fractions(n) local t = {} for i = 1, n do t[i / 2] = i end local s = 0 for i = 1, n do s = s + (t[i / 2] or 0) * (t[i] or 1) end return t, s end
local f, fs = fractions(24); show("fractions", f); print("fractions sum", fs)
local function negative(n) local t = {} for i = -n, n do t[i] = i end local c = 0 for i = -n, n do if t[i] == i then c = c + 1 end end return c end
print("negative", negative(20))
local function join(n) local t = {} for i = 2, n do t[i] = i end t[1] = 1 for i = 1, n do t[i] = t[i] + 1 end return t end
show("join", join(20))

-- Other tables inside: rows that are also held.
local function rows(n) local m = {} for i = 1, n do local r = {} for j = 1, n do r[j] = i * j end m[i] = r end return m end
local function trace(m, r, n) local s = 0 for i = 1, n do local q = m[i]; r[i] = r[i] + 1; s = s + q[i] + q[1] end return s end
local m = rows(20); print("rows", trace(m, m[3], 20), trace(m, m[20], 20)); show("row 3", m[3])
local function swap(m, n) for i = 1, n do for j = i + 1, n do local a, b = m[i], m[j]; a[j], b[i] = b[i], a[j] end end end
swap(m, 20); show("row 7", m[7])
m[21] = m[1]; local function copy(m, n) for i = 1, n do for j = 1, n do m[n + 1][j] = m[i][j] + m[1][j] end end end
copy(m, 20); show("row 1", m[1])

-- Errors on the way: what was done stays done, and the tables have their items.
local function fail(t, n) for i = 1, n do t[i] = t[i] + 1 if i == 30 then t[i] = t[i] .. {} end end end
local e = range(40); print(pcall(fail, e, 40)); show("after error", e)
local function bad(t, n) for i = 1, n do t[i] = t[i] * 2 end end
local w = range(20); w[17] = "x"; print(pcall(bad, w, 20)); show("after bad", w)
local w2 = range(20); w2[17] = "8"; print(pcall(bad, w2, 20)); show("strings", w2)
print(pcall(bad, 5, 20)); print(pcall(bad, nil, 20)); print(pcall(bad, {}, 0))
local function early(t, n) for i = 1, n do t[i] = -t[i] if i == 25 then return i, t[i] end end end
local er = range(40); print("early", early(er, 40)); show("early", er)

-- Metamethods see the items.
local mt = setmetatable({}, {__lt = function(a, b) return #watched > 0 end, __add = function(a, b) watched[#watched + 1] = "seen"; return #watched end})
local function compare(t, n) local c = 0 for i = 1, n do if t[i] < t[i + 1] then c = c + 1 end t[i] = t[i] end return c end
watched = {}; for i = 1, 19 do watched[i] = setmetatable({}, getmetatable(mt)) end watched[20] = mt; watched[21] = mt
print("compare", compare(watched, 20))
local function adding(t, n) local s = 0 for i = 1, n do s = t[i] + s end return s, #t end
print("adding", adding(watched, 20))

-- Collections inside.
local function churn(n) local keep = {} for i = 1, n do local r = {i, {i}}; keep[i % 50 + 1] = r; if i % 1000 == 0 then keep[#keep + 1] = {i, {i}} end end local s = 0 for i = 1, #keep do local r = keep[i] s = s + r[1] + r[2][1] end return #keep, s end
print("churn", churn(200000))
local function strings(n) local t = {} for i = 1, n do t[i] = "item " .. i end local c = 0 for i = 1, n do if t[i] == "item " .. i then c = c + 1 end end return c end
print("strings", strings(50000))

-- Program variables a loop updates.
total, count = 0, 0
local list = range(100)
local function tally() for i = 1, #list do total = total + list[i]; count = count + 1; if list[i] == 90 then list = range(3) end end end
print(pcall(tally)); print("tally", total, count, #list)
local function grow(t) local i = 1 while t[i] do if i < 64 then t[#t + 1] = t[i] + 1 end i = i + 1 end return i end
local g = {1}; print("grow", grow(g)); show("grow", g)
for _, v in ipairs(g) do g[#g + 1 > 100 and 1 or #g + 1] = v if #g > 120 then break end end print("ipairs", #g, g[1])
local function nan(t, n) local k = 0 / 0 for i = 1, n do if t[k] ~= nil then return "?" end end t[k] = 1 end
print(pcall(nan, range(20), 20))
local big = range(20); local function far(t, n) for i = 1, n do t[i * 2 ^ 40] = i end local s = 0 for i = 1, n do s = s + t[i * 2 ^ 40] end return s end
print("far", far(big, 20), #big)
