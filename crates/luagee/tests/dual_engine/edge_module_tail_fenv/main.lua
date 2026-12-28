-- Regression: a required module's direct caller is `require` (a library function),
-- so `return getfenv(1)` / `getfenv(2)` return globals, `return setfenv(1, ...)` errors
-- with "'setfenv' cannot change environment of given object", and level 3 / tail level 2
-- reach the requirer's own environment.

local function run_in_custom_env(fn)
    local custom = setmetatable({ marker = "outer_env" }, { __index = _G })
    setfenv(fn, custom)
    return fn(), custom
end

-- 1. Module ending in `return getfenv(1)` sees `require` -> globals.
local e_tail1, custom1 = run_in_custom_env(function()
    local e = require("mod_tail_get1")
    return e
end)
assert(e_tail1 == _G and e_tail1 ~= custom1)

-- 2. Module ending in `return setfenv(1, env)` tries to change `require`'s env -> error, requirer untouched.
local ok_set, err_set = pcall(function()
    local _ = require("mod_tail_set1")
    return who
end)
assert(ok_set == false, "expected setfenv on require to fail")
assert(
    tostring(err_set):find("'setfenv' cannot change environment of given object", 1, true),
    "unexpected error: " .. tostring(err_set)
)
assert(who == nil, "global env must remain untouched")

-- 3. Module calling non-tail `getfenv(2)` sees `require` -> globals.
local e_get2, custom2 = run_in_custom_env(function()
    local e = require("mod_get2")
    return e
end)
assert(e_get2 == _G and e_get2 ~= custom2)

-- 4. Module calling non-tail `getfenv(3)` sees the requirer's custom env.
local e_get3, custom3 = run_in_custom_env(function()
    local e = require("mod_get3")
    return e
end)
assert(e_get3 == custom3 and e_get3.marker == "outer_env")

-- 5. Module ending in `return getfenv(2)` sees the requirer's custom env.
local e_tail2, custom4 = run_in_custom_env(function()
    local e = require("mod_tail_get2")
    return e
end)
assert(e_tail2 == custom4 and e_tail2.marker == "outer_env")

-- 6. Preloaded module ending in `return getfenv(1)` / `return setfenv(1, ...)`.
package.preload["pre_tail_get1"] = function()
    return getfenv(1)
end
package.preload["pre_tail_set1"] = function()
    return setfenv(1, setmetatable({ who = "pre" }, { __index = _G }))
end
local e_pre, custom5 = run_in_custom_env(function()
    local e = require("pre_tail_get1")
    return e
end)
assert(e_pre == _G and e_pre ~= custom5)
local ok_pre, err_pre = pcall(require, "pre_tail_set1")
assert(ok_pre == false and tostring(err_pre):find("'setfenv' cannot change environment of given object", 1, true))
assert(who == nil)

print("EDGE_MODULE_TAIL_FENV_OK", e_tail1 == _G, ok_set, e_get2 == _G, e_get3.marker, e_tail2.marker, ok_pre)
