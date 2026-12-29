-- expect: ok
-- contract: in_contract

local G = _G
local rawget, rawset, setmetatable, setfenv, assert, print, package, module =
    rawget, rawset, setmetatable, setfenv, assert, print, package, module

-- 1. Existing package.loaded[name] with __index providing _NAME:
--    PUC Lua 5.1 / LuaJIT module() checks _NAME via lua_getfield (__index),
--    so non-nil _NAME from __index skips modinit (_M/_NAME/_PACKAGE writes).
do
    local idx_keys = {}
    local mt = {
        __index = function(_, k)
            idx_keys[#idx_keys + 1] = k
            if k == "_NAME" then
                return "already_initialized"
            end
            return nil
        end,
    }
    local existing = setmetatable({}, mt)
    package.loaded["m_idx_skip"] = existing
    local function setup()
        module("m_idx_skip")
    end
    setup()
    assert(#idx_keys == 1 and idx_keys[1] == "_NAME",
        "expected __index('_NAME'), got count=" .. #idx_keys)
    assert(rawget(existing, "_M") == nil, "raw _M must not be written when __index('_NAME') is non-nil")
    assert(rawget(existing, "_NAME") == nil, "raw _NAME must not be written")
    assert(rawget(existing, "_PACKAGE") == nil, "raw _PACKAGE must not be written")
    print("sec1", #idx_keys, idx_keys[1], rawget(existing, "_M"))
end

-- 2. Existing package.loaded[name] with __newindex function:
--    PUC Lua 5.1 / LuaJIT modinit() sets _M, _NAME, _PACKAGE via lua_setfield (__newindex).
do
    local writes = {}
    local mt = {
        __newindex = function(t, k, v)
            writes[#writes + 1] = k
            rawset(t, k, v)
        end,
    }
    local existing = setmetatable({}, mt)
    package.loaded["pkg.sub.m_new"] = existing
    local function setup()
        module("pkg.sub.m_new")
    end
    setup()
    assert(#writes == 3, "expected 3 __newindex writes, got " .. #writes)
    assert(writes[1] == "_M" and writes[2] == "_NAME" and writes[3] == "_PACKAGE",
        "unexpected write order: " .. writes[1] .. "," .. writes[2] .. "," .. writes[3])
    assert(rawget(existing, "_M") == existing)
    assert(rawget(existing, "_NAME") == "pkg.sub.m_new")
    assert(rawget(existing, "_PACKAGE") == "pkg.sub.")
    print("sec2", writes[1], writes[2], writes[3], rawget(existing, "_PACKAGE"))
end

-- 3. Existing package.loaded[name] with __newindex pointing to a backing table
--    and __index returning nil for _NAME.
do
    local backing = {}
    local idx_seen = 0
    local mt = {
        __index = function()
            idx_seen = idx_seen + 1
            return nil
        end,
        __newindex = backing,
    }
    local proxy = setmetatable({}, mt)
    package.loaded["m_proxy"] = proxy
    local function setup()
        module("m_proxy")
    end
    setup()
    assert(idx_seen == 1, "expected 1 __index call, got " .. idx_seen)
    assert(rawget(proxy, "_NAME") == nil, "proxy must remain empty")
    assert(backing._M == proxy, "backing._M must be proxy")
    assert(backing._NAME == "m_proxy", "backing._NAME mismatch")
    assert(backing._PACKAGE == "", "backing._PACKAGE mismatch")
    print("sec3", idx_seen, backing._M == proxy, backing._NAME, backing._PACKAGE)
end

-- 4. Existing package.loaded[name] with __index table chain (charges 1 fuel per hop).
do
    local leaf = { _NAME = "from_chain" }
    local mid = setmetatable({}, { __index = leaf })
    local existing = setmetatable({}, { __index = mid })
    package.loaded["m_chain"] = existing
    local function setup()
        module("m_chain")
    end
    setup()
    assert(rawget(existing, "_M") == nil)
    assert(existing._NAME == "from_chain")
    print("sec4", existing._NAME, rawget(existing, "_M"))
end

-- Restore global env just in case.
setfenv(1, G)
