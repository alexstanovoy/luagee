-- expect: ok
-- contract: in_contract
-- LuaJIT / OpenResty table.* extensions, lazy preload, package.loaders protocol, and deterministic pairs order.

-- Lazy preload populates table.* when required.
local tnew = require("table.new")
local tclr = require("table.clear")
local tnkeys = require("table.nkeys")
local tisempty = require("table.isempty")
local tisarray = require("table.isarray")
local tclone = require("table.clone")

assert(table.new == tnew and table.clear == tclr)
assert(table.nkeys == tnkeys and table.isempty == tisempty)
assert(table.isarray == tisarray and table.clone == tclone)

-- Empty, dense array, holey array, hash, and mixed shapes.
local e = tnew(4, 2)
assert(tnkeys(e) == 0 and tisempty(e) and tisarray(e))

local a = { 10, 20, 30, 40 }
assert(tnkeys(a) == 4 and not tisempty(a) and tisarray(a))
a[2] = nil
assert(tnkeys(a) == 3 and not tisempty(a) and not tisarray(a))
a[2] = 20
assert(tisarray(a))
a.k = "v"
assert(tnkeys(a) == 5 and not tisarray(a))
a.k = nil
assert(tnkeys(a) == 4 and tisarray(a))

-- Shallow clone preserves values and insertion order, drops metatable.
local mt = { __index = function() return 99 end }
local orig = setmetatable({ 1, 2, 3, alpha = "a", beta = "b" }, mt)
local cp = tclone(orig)
assert(getmetatable(cp) == nil)
assert(cp ~= orig and cp[1] == 1 and cp[3] == 3 and cp.alpha == "a" and cp.beta == "b")

local order_orig, order_cp = {}, {}
for k, v in pairs(orig) do order_orig[#order_orig + 1] = tostring(k) .. "=" .. tostring(v) end
for k, v in pairs(cp) do order_cp[#order_cp + 1] = tostring(k) .. "=" .. tostring(v) end
assert(table.concat(order_orig, ",") == table.concat(order_cp, ","))

cp[1] = 999
assert(orig[1] == 1 and cp[1] == 999)

tclr(orig)
assert(tisempty(orig) and tnkeys(orig) == 0 and tisarray(orig))
assert(getmetatable(orig) == mt)

-- package.loaders custom searcher protocol and cycle detection.
local custom_hits = 0
local saved_count = #package.loaders
package.loaders[saved_count + 1] = function(name)
    if name == "custom.alpha" then
        return function(modname)
            custom_hits = custom_hits + 1
            return { loaded_as = modname }
        end
    elseif name == "custom.cycle_a" then
        return function() return require("custom.cycle_b") end
    elseif name == "custom.cycle_b" then
        return function() return require("custom.cycle_a") end
    end
    return "\n\tno custom '" .. name .. "'"
end

local mod = require("custom.alpha")
assert(mod.loaded_as == "custom.alpha" and custom_hits == 1)
assert(require("custom.alpha") == mod and custom_hits == 1)

local ok_cyc, err_cyc = pcall(require, "custom.cycle_a")
assert(not ok_cyc and tostring(err_cyc):find("loop or previous error", 1, true) ~= nil)

package.loaders[saved_count + 1] = nil
package.loaded["custom.alpha"] = nil

print("stdlib_table_extensions", table.concat(order_cp, ","), custom_hits)
