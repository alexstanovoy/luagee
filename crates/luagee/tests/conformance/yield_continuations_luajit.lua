-- Resumable coroutine.yield across all VM metamethods, pcall/xpcall, tostring,
-- table.foreach, table.foreachi, and table.move (diffed byte-for-byte against LuaJIT 2.1 -joff).

local function drive(fn, transform)
    local co = coroutine.create(fn)
    local yields = {}
    local send = nil
    while true do
        local r
        if send ~= nil then
            r = {coroutine.resume(co, unpack(send))}
        else
            r = {coroutine.resume(co)}
        end
        if not r[1] then
            return false, r[2], yields
        end
        if coroutine.status(co) == "dead" then
            return true, r, yields
        end
        yields[#yields + 1] = r[2]
        if transform then
            send = {transform(r[2], #yields)}
        else
            send = {r[2]}
        end
    end
end

-- 1. All arithmetic and unary metamethods (__add, __sub, __mul, __div, __mod, __pow, __unm)
do
    local function mk(v)
        return setmetatable({v = v}, {
            __add = function(a, b)
                local p = coroutine.yield("add1:" .. a.v .. ":" .. b.v)
                local q = coroutine.yield("add2:" .. p)
                return a.v + b.v + q
            end,
            __sub = function(a, b) return a.v - b.v + coroutine.yield("sub") end,
            __mul = function(a, b) return a.v * b.v + coroutine.yield("mul") end,
            __div = function(a, b) return a.v / b.v + coroutine.yield("div") end,
            __mod = function(a, b) return a.v % b.v + coroutine.yield("mod") end,
            __pow = function(a, b) return a.v ^ b.v + coroutine.yield("pow") end,
            __unm = function(a) return -a.v + coroutine.yield("unm") end,
        })
    end
    local ok, res, ys = drive(function()
        local a, b = mk(10), mk(3)
        return a + b, a - b, a * b, a / b, a % b, a ^ b, -a
    end, function(tag, idx)
        if tag:sub(1, 4) == "add1" then return "P" end
        return idx
    end)
    assert(ok)
    print("arith", res[2], res[3], res[4], math.floor(res[5] * 100), res[6], res[7], res[8])
    print("arith_y", table.concat(ys, ","))
end

-- 2. Direct coroutine.yield as metamethod (including userdata __len via newproxy)
do
    local t = setmetatable({}, {
        __add = coroutine.yield,
        __unm = coroutine.yield,
    })
    local u = newproxy(true)
    getmetatable(u).__len = coroutine.yield
    local co = coroutine.create(function()
        return (t + 7), (-t), (#u)
    end)
    local ok1, a, b = coroutine.resume(co)
    local ok2, c = coroutine.resume(co, 100)
    local ok3, d = coroutine.resume(co, 200)
    local ok4, r1, r2, r3 = coroutine.resume(co, 300)
    print("direct_mm", ok1, a == t, b, ok2, c == t, ok3, d == u, ok4, r1, r2, r3)
end

-- 3. __len (userdata) and multi-operand __concat chain
do
    local mt = {
        __concat = function(a, b)
            local sa = type(a) == "table" and a.tag or tostring(a)
            local sb = type(b) == "table" and b.tag or tostring(b)
            local sep = coroutine.yield("cat:" .. sa .. "+" .. sb)
            return setmetatable({tag = sa .. sep .. sb}, getmetatable(type(a) == "table" and a or b))
        end,
    }
    local function box(s) return setmetatable({tag = s}, mt) end
    local u = newproxy(true)
    getmetatable(u).__len = function()
        local bonus = coroutine.yield("len:u")
        return 5 + bonus
    end
    local ok, res, ys = drive(function()
        local x = box("A") .. box("B") .. "C" .. 4 .. box("D")
        return x.tag, #u
    end, function(tag)
        if tag:sub(1, 4) == "cat:" then return "|" end
        return 10
    end)
    assert(ok)
    print("len_cat", res[2], res[3], table.concat(ys, ","))
end

-- 4. Comparisons: __eq (==, ~=), __lt (<, >), __le (<=, >=), and Lua 5.1 <= fallback via not __lt(b, a)
do
    local cmp_mt = {
        __eq = function(a, b)
            coroutine.yield("eq:" .. a.v .. ":" .. b.v)
            return a.v == b.v
        end,
        __lt = function(a, b)
            coroutine.yield("lt:" .. a.v .. ":" .. b.v)
            return a.v < b.v
        end,
        __le = function(a, b)
            coroutine.yield("le:" .. a.v .. ":" .. b.v)
            return a.v <= b.v
        end,
    }
    local lt_only_mt = {
        __lt = function(a, b)
            coroutine.yield("lt_fb:" .. a.v .. ":" .. b.v)
            return a.v < b.v
        end,
    }
    local function c(v) return setmetatable({v = v}, cmp_mt) end
    local function f(v) return setmetatable({v = v}, lt_only_mt) end
    local ok, res, ys = drive(function()
        local out = {}
        out[#out + 1] = (c(2) == c(2)) and "eqT" or "eqF"
        out[#out + 1] = (c(2) == c(3)) and "eqT" or "eqF"
        out[#out + 1] = (c(2) ~= c(3)) and "neT" or "neF"
        out[#out + 1] = (c(2) ~= c(2)) and "neT" or "neF"
        out[#out + 1] = (c(1) < c(2)) and "ltT" or "ltF"
        out[#out + 1] = (c(2) > c(1)) and "gtT" or "gtF"
        out[#out + 1] = (c(2) <= c(2)) and "leT" or "leF"
        out[#out + 1] = (c(3) >= c(2)) and "geT" or "geF"
        out[#out + 1] = (f(2) <= f(2)) and "fbEqT" or "fbEqF"
        out[#out + 1] = (f(3) <= f(2)) and "fbGtT" or "fbGtF"
        out[#out + 1] = (f(2) >= f(3)) and "fbGeT" or "fbGeF"
        return table.concat(out, " ")
    end)
    assert(ok)
    print("cmp", res[2])
    print("cmp_y", table.concat(ys, ","))
end

-- 5. __index (function, chained table->table->function, self method) & __newindex (function, chained)
do
    local log = {}
    local leaf = setmetatable({}, {
        __index = function(t, k)
            local extra = coroutine.yield("idx:" .. tostring(k))
            if k == "method" then
                return function(self, arg)
                    local z = coroutine.yield("meth:" .. arg)
                    return self.id .. ":" .. arg .. ":" .. z
                end
            end
            return tostring(k) .. "=" .. extra
        end,
        __newindex = function(t, k, v)
            local tag = coroutine.yield("newidx:" .. tostring(k) .. "=" .. tostring(v))
            log[#log + 1] = tostring(k) .. ":" .. tostring(v) .. ":" .. tag
        end,
    })
    local mid = setmetatable({}, {__index = leaf, __newindex = leaf})
    local top = setmetatable({id = "OBJ"}, {__index = mid, __newindex = mid})
    local ok, res, ys = drive(function()
        local a = top.alpha
        local b = top:method("hi")
        top.beta = 42
        return a, b
    end, function(tag)
        return "R(" .. tag .. ")"
    end)
    assert(ok)
    print("idx_newidx", res[2], res[3], table.concat(log, ";"))
    print("idx_y", table.concat(ys, ","))
end

-- 6. __call (direct + tailcall + callable table as __add metamethod) & generic for (TFORLOOP)
do
    local callable = setmetatable({name = "CAL"}, {
        __call = function(self, x, y)
            local sx = type(x) == "table" and ("T" .. x.v) or tostring(x)
            local r = coroutine.yield("call:" .. sx)
            return self.name .. ":" .. sx .. ":" .. tostring(y) .. ":" .. r
        end,
    })
    local add_via_call = setmetatable({v = 9}, {__add = callable})
    local function tail_call(x)
        return callable(x, "T")
    end
    local function iter(max, i)
        i = i + 1
        if i <= max then
            local v = coroutine.yield("iter:" .. i)
            return i, v
        end
    end
    local ok, res, ys = drive(function()
        local s = {}
        for i, v in iter, 3, 0 do
            s[#s + 1] = i .. "=" .. v
        end
        local added = add_via_call + 5
        return tail_call("Z"), table.concat(s, "|"), added
    end, function(tag)
        return "V(" .. tag .. ")"
    end)
    assert(ok)
    print("call_for", res[2], res[3], res[4])
    print("call_for_y", table.concat(ys, ","))
end

-- 7. pcall & xpcall: return values, error after yield, nested pcall/xpcall/metamethod,
--    xpcall error handler boundary, coroutine.create(pcall), coroutine.create(coroutine.yield)
do
    local adder = setmetatable({}, {
        __add = function()
            local x = coroutine.yield("mm_in_pcall")
            if x == "boom" then error("mm_err") end
            return x * 2
        end,
    })
    local ok, res, ys = drive(function()
        local ok1, v1, v2 = pcall(function()
            local a = coroutine.yield("p1")
            local b = coroutine.yield("p2")
            return a + 1, b + 2
        end)
        local ok2, v3, v4 = pcall(function()
            local ok_in, v_in = xpcall(function()
                return adder + 1
            end, function(e)
                return "handled:" .. tostring(e):gsub("^.-:%d+: ", "")
            end)
            return ok_in, v_in
        end)
        local ok3, err3 = xpcall(function()
            local _ = adder + 1
        end, function(e)
            return "caught:" .. tostring(e):gsub("^.-:%d+: ", "")
        end)
        local ok4, err4 = xpcall(function()
            coroutine.yield("before_err")
            error("fail_for_yield_errh")
        end, function()
            coroutine.yield("cannot_yield_in_errh")
            return "unreachable"
        end)
        return ok1, v1, v2, ok2, v3, v4, ok3, err3, ok4, err4
    end, function(tag, idx)
        if tag == "mm_in_pcall" then
            return idx == 3 and 21 or "boom"
        end
        return idx * 10
    end)
    assert(ok)
    print("pcall_xpcall", res[2], res[3], res[4], res[5], res[6], res[7], res[8], res[9], res[10], res[11])
    print("pcall_y", table.concat(ys, ","))

    local co_p = coroutine.create(pcall)
    local a1, a2 = coroutine.resume(co_p, function()
        local v = coroutine.yield("direct_pcall")
        return v, v + 1
    end)
    local b1, b2, b3, b4 = coroutine.resume(co_p, 77)
    print("co_pcall", a1, a2, b1, b2, b3, b4)

    local co_y = coroutine.create(coroutine.yield)
    local y1, y2, y3 = coroutine.resume(co_y, "m", "n")
    local z1, z2, z3 = coroutine.resume(co_y, "p", "q")
    print("co_yield", y1, y2, y3, z1, z2, z3)
end

-- 8. tostring, table.foreach, table.foreachi, table.move (__eq)
do
    local tstr = setmetatable({name = "widget"}, {
        __tostring = function(self)
            local suffix = coroutine.yield("tostr")
            return self.name .. ":" .. suffix, "second"
        end,
    })
    local ok, res, ys = drive(function()
        local a, b = tostring(tstr)
        local fi_sum = 0
        local fi_stop = table.foreachi({10, 20, 30}, function(i, v)
            local add = coroutine.yield("fi:" .. i .. ":" .. v)
            fi_sum = fi_sum + v + add
            if i == 2 then return "stop2" end
        end)
        local fe_ret = table.foreach({only = 99}, function(k, v)
            local add = coroutine.yield("fe:" .. k .. ":" .. v)
            return v + add
        end)
        local eq_mt = {
            __eq = function()
                return coroutine.yield("move_eq")
            end,
        }
        local src = setmetatable({1, 2, 3, 4}, eq_mt)
        local dst = setmetatable({10, 20, 30, 40}, eq_mt)
        table.move(src, 1, 3, 2, dst)
        return a, b, fi_sum, fi_stop, fe_ret, table.concat(dst, ",")
    end, function(tag)
        if tag == "tostr" then return "OK" end
        if tag == "move_eq" then return true end
        return 1
    end)
    assert(ok)
    print("stdlib", res[2], res[3], res[4], res[5], res[6], res[7])
    print("stdlib_y", table.concat(ys, ","))
end
