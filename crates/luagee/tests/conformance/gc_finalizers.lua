-- Deterministic userdata `__gc` finalizers and `newproxy` conformance test.
-- Every helper constructs proxies in its own stack frame so no dead loop-local
-- register lingers across stress modes.

-- 1. `newproxy` basics, shared metatable, protected `__metatable`, validation.
do
    local p0, pn, pf = newproxy(), newproxy(nil), newproxy(false)
    print("basics", type(p0), getmetatable(p0), type(pn), getmetatable(pn), type(pf), getmetatable(pf))

    local pt = newproxy(true)
    local ps = newproxy(pt)
    print("shared", pt ~= ps, getmetatable(pt) == getmetatable(ps), type(getmetatable(pt)))

    local mt = getmetatable(pt)
    mt.__metatable = "locked"
    local pl = newproxy(pt)
    local tbl = setmetatable({}, mt)
    local p_from_tbl = newproxy(tbl)
    print("protected", getmetatable(pl), getmetatable(p_from_tbl))

    for _, arg in ipairs({ 1, "x", {}, newproxy(false) }) do
        local ok, err = pcall(function() local _ = newproxy(arg) end)
        print("bad", type(arg), ok, err:find("boolean or proxy expected", 1, true) ~= nil)
    end
end

-- 2. Strict reverse creation order (LIFO) across 30 proxies.
do
    local log = {}
    local ids = setmetatable({}, { __mode = "k" })
    local function build()
        local base = newproxy(true)
        getmetatable(base).__gc = function(o)
            log[#log + 1] = ids[o]
        end
        local keep = { base }
        local drop = {}
        ids[base] = 0
        for i = 1, 30 do
            local p = newproxy(base)
            ids[p] = i
            if i <= 15 then keep[#keep + 1] = p else drop[#drop + 1] = p end
        end
        return keep, drop
    end
    local keep, drop = build()
    drop = nil
    collectgarbage()
    print("lifo1", table.concat(log, ","))
    keep = nil
    collectgarbage()
    print("lifo2", table.concat(log, ","))
end

-- 3. Resurrection runs `__gc` once; finalized userdata is cleared from weak values.
do
    local saved
    local count = 0
    local function make()
        local u = newproxy(true)
        getmetatable(u).__gc = function(o)
            count = count + 1
            saved = o
        end
        return u
    end
    local u = make()
    u = nil
    collectgarbage()
    print("resurrect1", count, saved ~= nil)
    local wv = setmetatable({}, { __mode = "v" })
    wv[1] = saved
    collectgarbage()
    print("resurrect_wv", wv[1], count)
    saved = nil
    collectgarbage()
    collectgarbage()
    print("resurrect2", count)
end

-- 4. Weak keys (ephemerons), weak values, weak-kv, and ephemeron chains.
do
    local wk = setmetatable({}, { __mode = "k" })
    local wv = setmetatable({}, { __mode = "v" })
    local wkv = setmetatable({}, { __mode = "kv" })
    local seen = {}
    local function make()
        local u = newproxy(true)
        wk[u] = { val = 777, deep = { tag = "ok" } }
        wv[1] = u
        wkv[u] = 42
        wkv[99] = u
        getmetatable(u).__gc = function(o)
            seen[1] = wk[o] and wk[o].val or -1
            seen[2] = wk[o] and wk[o].deep and wk[o].deep.tag or "no"
            seen[3] = tostring(wv[1])
            seen[4] = tostring(wkv[o])
            seen[5] = tostring(wkv[99])
        end
        return u
    end
    local u = make()
    u = nil
    collectgarbage()
    print("weak1", table.concat(seen, ","))
    collectgarbage()
    print("weak2", next(wk), next(wkv))
end

-- 5. Weak-value metatable clears `__gc`, and tables with `__gc` are NOT finalized in Lua 5.1/LuaJIT.
do
    local ran_wmt = false
    local function arm()
        local uw = newproxy(true)
        setmetatable(getmetatable(uw), { __mode = "v" })
        getmetatable(uw).__gc = function() ran_wmt = true end
        return uw
    end
    local uw = arm()
    uw = nil
    collectgarbage()

    local ran_tbl = false
    local function arm_tbl()
        return setmetatable({}, { __gc = function() ran_tbl = true end })
    end
    local t = arm_tbl()
    t = nil
    collectgarbage()
    print("no_gc", ran_wmt, ran_tbl)
end

-- 6. Late `__gc` attachment, live mutation/clearing, callable table `__gc`, reentrant GC, yield rejection.
do
    local log = {}
    local function make_live()
        local u1 = newproxy(true)
        collectgarbage()
        local m1 = getmetatable(u1)
        m1.__gc = function() log[#log + 1] = "old_u1" end

        local u2 = newproxy(true)
        local m2 = getmetatable(u2)
        m2.__gc = function() log[#log + 1] = "u2" end

        local u3 = newproxy(true)
        getmetatable(u3).__gc = function()
            log[#log + 1] = "u3"
            m2.__gc = nil
            m1.__gc = function() log[#log + 1] = "new_u1" end
        end
        return { u1, u2, u3 }
    end
    local b = make_live()
    b = nil
    collectgarbage()
    print("live_mut", table.concat(log, ","))

    local called = false
    local function make_callable()
        local ut = newproxy(true)
        getmetatable(ut).__gc = setmetatable({}, {
            __call = function(_, o) called = (type(o) == "userdata") end
        })
        return ut
    end
    local ut = make_callable()
    ut = nil
    collectgarbage()
    print("callable", called)

    local re = {}
    local function make_re()
        local r1 = newproxy(true)
        getmetatable(r1).__gc = function() re[#re + 1] = "r1" end
        local r2 = newproxy(true)
        getmetatable(r2).__gc = function()
            re[#re + 1] = "r2_start"
            collectgarbage()
            re[#re + 1] = "r2_end"
        end
        return { r1, r2 }
    end
    local rb = make_re()
    rb = nil
    collectgarbage()
    print("reentrant", table.concat(re, ","))
end
