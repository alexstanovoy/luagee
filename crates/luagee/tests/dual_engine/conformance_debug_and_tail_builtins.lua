-- expect: ok
-- contract: in_contract
-- Lua 5.1 / LuaJIT 2.1 conformance regressions: debug.getinfo end lines, tail calls to resumable
-- builtins, pcall alias errors, require sentinel, tonumber leading '+', pairs builtin next,
-- load reader numeric coercion, debug.traceback/getinfo(0), and tail-called getfenv.

-- 1. debug.getinfo reports definition and end lines.
local function lines(f)
    local info = debug.getinfo(f, "S")
    return info.linedefined, info.lastlinedefined
end
local main_fn = assert(loadstring("return function()\nreturn 42\nend\n\n", "@meta"))
local ms, me = lines(main_fn)
local ns, ne = lines(main_fn())
local cs, ce = lines(assert)
assert(ms == 0 and me == 5 and ns == 1 and ne == 3 and cs == -1 and ce == -1)

-- 2. Tail calls to resumable builtins pop caller frame.
local outer_env = {
    tag = "outer",
    pcall = pcall,
    xpcall = xpcall,
    getfenv = getfenv,
    tostring = tostring,
    setmetatable = setmetatable,
    debug = debug,
    table = table,
    string = string,
    error = error,
}
local function tail_pcall()
    return pcall(function() return getfenv(2), getfenv(3) end)
end
setfenv(tail_pcall, outer_env)
local ok, e2, e3 = tail_pcall()
assert(ok == true and e2 ~= outer_env and e2 == _G and e3 ~= outer_env and e3 == _G)

local function tail_tostring()
    local obj = setmetatable({}, {
        __tostring = function() return debug.traceback("ts") end,
    })
    return tostring(obj)
end
local tb = tail_tostring()
assert(tb:find("tail_tostring", 1, true) == nil)

local function tail_pcall_err()
    return pcall(function() error("boom") end)
end
local ok_e, msg_e = tail_pcall_err()
assert(ok_e == false and tostring(msg_e):find("boom", 1, true) ~= nil)

local mt = {
    __add = function()
        return pcall(function() return 77 end)
    end,
}
assert((setmetatable({}, mt) + 1) == true)

local function tail_sort()
    return table.sort({ 3, 1, 2 }, function(a, b)
        local st = debug.traceback("sort")
        assert(st:find("tail_sort", 1, true) == nil)
        return a < b
    end)
end
tail_sort()

local function tail_gsub()
    return string.gsub("ab", "%a", function(ch)
        local st = debug.traceback("gsub")
        assert(st:find("tail_gsub", 1, true) == nil)
        return ch:upper()
    end)
end
local gs, gn = tail_gsub()
assert(gs == "AB" and gn == 2)

-- 3. pcall missing argument error names callee alias.
local myp = pcall
local ok_a, err_a = pcall(function() myp() end)
assert(ok_a == false and tostring(err_a):find("bad argument #1 to 'myp'", 1, true) ~= nil)

-- 4. require uses unforgeable loading sentinel.
package.loaded["x_forge"] = package.loaded
assert(require("x_forge") == package.loaded)
package.loaded["x_forge"] = nil

-- 5. tonumber with base accepts leading '+'.
assert(tonumber("+ff", 16) == 255)
assert(tonumber("+101", 2) == 5)
assert(tonumber("+0xff", 16) == 255)
assert(tonumber(" +42 ", 10) == 42)
assert(tonumber("+", 16) == nil)
assert(tonumber("-+1", 16) == nil)

-- 6. pairs captures builtin next, not global _G.next.
local saved_next = _G.next
_G.next = function() error("hijacked") end
local sum = 0
for _, v in pairs({ a = 10, b = 20, c = 30 }) do
    sum = sum + v
end
_G.next = saved_next
assert(sum == 60)

-- 7. load reader coerces numeric chunks to strings.
local chunks = { "return ", 123, " + ", 4.5 }
local ci = 0
local loaded, lerr = load(function()
    ci = ci + 1
    return chunks[ci]
end)
assert(loaded ~= nil, tostring(lerr))
assert(loaded() == 127.5)

-- 8. debug.traceback and debug.getinfo(0).
local tb_empty = debug.traceback("")
assert(tb_empty:sub(1, 17) == "\nstack traceback:")
assert(debug.traceback():sub(1, 16) == "stack traceback:")
assert(debug.traceback(nil) == nil)
assert(debug.traceback(false) == false)

local co = coroutine.create(function()
    local function inner_yield()
        coroutine.yield("paused")
    end
    inner_yield()
end)
assert(coroutine.resume(co) == true)
local tb_co = debug.traceback(co, "hi")
assert(type(tb_co) == "string" and tb_co:sub(1, 19) == "hi\nstack traceback:")
assert(tb_co:find("inner_yield", 1, true) ~= nil)
local tb_co_nomsg = debug.traceback(co)
assert(type(tb_co_nomsg) == "string" and tb_co_nomsg:sub(1, 16) == "stack traceback:")
assert(tb_co_nomsg:find("inner_yield", 1, true) ~= nil)
assert(debug.traceback(co, false) == false)
assert(debug.traceback(co, nil) == nil)

local info0 = debug.getinfo(0)
assert(info0 ~= nil and info0.func == debug.getinfo)

-- 9. Tail-called getfenv sees surviving Lua or protected caller.
local get = getfenv
local function tail_get() return get(1) end
local function outer_get()
    local env = tail_get()
    return env
end
local caller_env = {}
setfenv(tail_get, {})
setfenv(outer_get, caller_env)
local ok_tg, prot_env = pcall(tail_get)
assert(outer_get() == caller_env and ok_tg and prot_env == _G)

print("conformance_debug_and_tail_builtins", sum, gs, gn)
