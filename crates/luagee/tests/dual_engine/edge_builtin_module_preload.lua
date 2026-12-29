-- expect: ok
-- contract: in_contract
-- Built-in lazy preload modules (string.buffer, table.*) and global libraries:
-- package.preload inspection, error overrides, nil/false removal, restoration,
-- non-table package.preload errors, package.loaded clearing, and C-stack limits.

-- 1. Built-in extension loaders exist as functions in package.preload from startup.
local saved_buf = package.preload["string.buffer"]
local saved_new = package.preload["table.new"]
local saved_clear = package.preload["table.clear"]
local saved_nkeys = package.preload["table.nkeys"]
assert(type(saved_buf) == "function")
assert(type(saved_new) == "function")
assert(type(saved_clear) == "function")
assert(type(saved_nkeys) == "function")
assert(package.preload["math"] == nil)
assert(package.loaded["math"] == math)

-- 2. Replacing package.preload["table.new"] with an erroring loader makes pcall(require, ...) fail.
package.preload["table.new"] = function()
    error("disabled", 0)
end
local ok_new, res_new = pcall(require, "table.new")
assert(not ok_new and res_new == "disabled", "overridden table.new preload must fail")
assert(table.new == nil)

-- 3. Replacing package.preload["string.buffer"] with an erroring loader makes pcall(require, ...) fail.
package.preload["string.buffer"] = function()
    error("no_buf", 0)
end
local ok_buf_err, res_buf_err = pcall(require, "string.buffer")
assert(not ok_buf_err and res_buf_err == "no_buf", "overridden string.buffer preload must fail")

-- 4. Clearing package.preload["string.buffer"] = nil reports module missing.
package.preload["string.buffer"] = nil
local ok_buf_nil, err_buf_nil = pcall(require, "string.buffer")
assert(not ok_buf_nil)
assert(tostring(err_buf_nil):find("module 'string.buffer' not found", 1, true) ~= nil)
assert(tostring(err_buf_nil):find("no field package.preload['string.buffer']", 1, true) ~= nil)

-- 5. Setting package.preload["table.clear"] = false falls through to missing without no-preload note.
package.preload["table.clear"] = false
local ok_clr_false, err_clr_false = pcall(require, "table.clear")
assert(not ok_clr_false)
assert(tostring(err_clr_false):find("module 'table.clear' not found", 1, true) ~= nil)
assert(tostring(err_clr_false):find("no field package.preload", 1, true) == nil)
assert(table.clear == nil)

-- 6. Clearing a global library from package.loaded makes pcall(require, ...) report missing.
package.loaded["math"] = nil
local ok_math, err_math = pcall(require, "math")
assert(not ok_math)
assert(tostring(err_math):find("module 'math' not found", 1, true) ~= nil)
package.loaded["math"] = math
local ok_math2, m2 = pcall(require, "math")
assert(ok_math2 and m2 == math)

-- 7. Non-table package.preload errors even for built-in preload module names.
local saved_preload = package.preload
package.preload = "not_a_table"
local ok_bad_pre, err_bad_pre = pcall(require, "string.buffer")
assert(not ok_bad_pre)
assert(tostring(err_bad_pre):find("'package.preload' must be a table", 1, true) ~= nil)
package.preload = saved_preload

-- 8. Restoring saved built-in preload loaders works and direct calls attach extensions.
package.preload["table.new"] = saved_new
local ok_restored, fn_new = pcall(require, "table.new")
assert(ok_restored and type(fn_new) == "function" and table.new == fn_new)
local t = fn_new(2, 1)
t[1], t.k = 10, 20
assert(t[1] == 10 and t.k == 20)

package.preload["string.buffer"] = saved_buf
local ok_buf_ok, sb = pcall(require, "string.buffer")
assert(ok_buf_ok and type(sb) == "table" and sb.encode(42) == sb.encode(42))

local direct_clear = saved_clear("table.clear")
assert(type(direct_clear) == "function" and table.clear == direct_clear)
direct_clear(t)
assert(next(t) == nil)

-- 9. C stack overflow inside pcall(require, "table.nkeys") must still be caught as ok=false.
local depth_count = 0
local c_ok, c_err
local obj
obj = setmetatable({}, {
    __tostring = function()
        depth_count = depth_count + 1
        if depth_count < 99 then
            return string.format("%s", obj)
        end
        c_ok, c_err = pcall(require, "table.nkeys")
        return "hit"
    end,
})
assert(string.format("%s", obj) == "hit")
assert(c_ok == false and tostring(c_err):find("C stack overflow", 1, true) ~= nil)
assert(table.nkeys == nil)

local ok_nk, fn_nk = pcall(require, "table.nkeys")
assert(ok_nk and fn_nk({ a = 1, b = 2 }) == 2)

-- 10. package.preload["string.buffer"]() and reloading after clearing package.loaded return fresh tables.
local b1 = saved_buf("string.buffer")
local b2 = saved_buf("string.buffer")
assert(type(b1) == "table" and type(b2) == "table" and not rawequal(b1, b2))
b1.tag = 1
assert(b2.tag == nil, "direct string.buffer preload calls must return distinct tables")
assert(b1.encode(7) == b2.encode(7))

sb.custom = 99
package.loaded["string.buffer"] = nil
local sb2 = require("string.buffer")
assert(type(sb2) == "table" and not rawequal(sb, sb2))
assert(sb2.custom == nil, "reloading string.buffer after clearing package.loaded must return a fresh table")
assert(sb2.decode(sb2.encode("ok")) == "ok")

print("EDGE_BUILTIN_MODULE_PRELOAD_OK", ok_new, ok_buf_nil, ok_math, ok_bad_pre, c_ok, ok_nk, rawequal(b1, b2), rawequal(sb, sb2))
