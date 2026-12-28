-- Regression: reloading modules after clearing package.loaded[m] (nil or false),
-- returning false, recovering after a failed load, mixing dofile+require, or
-- mutating chunk environment via setfenv must execute the module fresh with
-- distinct tables, closures, captured cells, and initial _G environment in both
-- closed and open AOT modes with exact interpreter parity and 0 fuel drift.

-- 1. Fresh table on package.loaded.m = nil, = false, rawset, dynamic key, and alias.
SEQ = 0
local t1 = require("mod_table")
assert(t1.id == 1)
assert(require("mod_table") == t1)

package.loaded.mod_table = nil
local t2 = require("mod_table")
assert(t2 ~= t1, "nil reload must return a new table")
assert(t1.id == 1 and t2.id == 2)

package.loaded["mod_table"] = false
local t3 = require("mod_table")
assert(t3 ~= t2 and t3 ~= t1, "false reload must return a new table")
assert(t1.id == 1 and t2.id == 2 and t3.id == 3)

rawset(package.loaded, "mod_table", nil)
local t4 = require("mod_table")
assert(t4 ~= t3 and t4.id == 4 and t3.id == 3)

local loaded_alias = package.loaded
local dyn_key = "mod_" .. "table"
loaded_alias[dyn_key] = nil
local t5 = require("mod_table")
assert(t5 ~= t4 and t5.id == 5 and t4.id == 4)

-- Single require site inside a helper called across a loop.
local function load_table_mod()
    return require("mod_table")
end
local loop_seen = {}
for i = 1, 3 do
    package.loaded.mod_table = nil
    loop_seen[i] = load_table_mod()
end
assert(loop_seen[1] ~= loop_seen[2] and loop_seen[2] ~= loop_seen[3])
assert(loop_seen[1].id == 6 and loop_seen[2].id == 7 and loop_seen[3].id == 8)

-- Require called by value after clearing.
local req = require
package.loaded.mod_table = nil
local t9 = req("mod_table")
assert(t9 ~= loop_seen[3] and t9.id == 9 and loop_seen[3].id == 8)

-- 2. Captured locals and returned closures must be fresh per reload.
local c1 = require("mod_closure")
assert(c1() == 1 and c1() == 2)
package.loaded.mod_closure = nil
local c2 = require("mod_closure")
assert(c1 ~= c2, "reloaded closure must be distinct")
assert(c2() == 1, "reloaded closure must start with a fresh upvalue cell")
assert(c1() == 3, "earlier closure must retain its own upvalue cell")

-- 3. Module returning false re-executes on every require without mutating package.loaded.
FALSY_RUNS = 0
FALSY_LOG = {}
local f1 = require("mod_falsy")
local f2 = require("mod_falsy")
assert(f1 == false and f2 == false and FALSY_RUNS == 2)
assert(FALSY_LOG[1] ~= FALSY_LOG[2] and FALSY_LOG[1].run == 1 and FALSY_LOG[2].run == 2)

-- 4. Module that errors on first require re-executes cleanly on retry.
FLAKY_RUNS = 0
FLAKY_LOG = {}
local ok1 = pcall(require, "mod_flaky")
local ok2, fl = pcall(require, "mod_flaky")
assert(ok1 == false and ok2 == true and FLAKY_RUNS == 2)
assert(FLAKY_LOG[1] ~= FLAKY_LOG[2] and FLAKY_LOG[1].run == 1 and FLAKY_LOG[2].run == 2)
assert(fl == FLAKY_LOG[2])

-- 5. Module executed via both dofile and require, plus reload.
DOFILE_RUNS = 0
local d1 = dofile("mod_dofile")
local d2 = require("mod_dofile")
package.loaded.mod_dofile = nil
local d3 = require("mod_dofile")
assert(d1 ~= d2 and d2 ~= d3 and d1 ~= d3)
assert(d1.seq == 1 and d2.seq == 2 and d3.seq == 3)

-- 6. Reloaded module calling setfenv(1, ...) must start from _G on each reload.
ENV_VER = 10
local e1 = require("mod_env")
package.loaded.mod_env = nil
local e2 = require("mod_env")
assert(e1 ~= e2)
assert(e1.prev == 10 and e1.ver == 11)
assert(e2.prev == 11 and e2.ver == 12 and ENV_VER == 12)

-- 7. Clearing package.preload (nil or false) + package.loaded falls back to compiled file module.
package.preload.mod_preload_fallback = function()
    return { src = "preload" }
end
local p1 = require("mod_preload_fallback")
package.preload.mod_preload_fallback = nil
package.loaded.mod_preload_fallback = nil
local p2 = require("mod_preload_fallback")
assert(p1 ~= p2 and p1.src == "preload" and p2.src == "file")

package.preload.mod_preload_fallback = false
package.loaded.mod_preload_fallback = nil
local p3 = require("mod_preload_fallback")
assert(p3 ~= p2 and p3 ~= p1 and p3.src == "file")

-- Module whose package.preload entry is only ever set to false (never nil) must still load file module.
PRELOAD_FALSE_RUNS = 0
package.preload.mod_preload_false = false
local pf1 = require("mod_preload_false")
assert(pf1.src == "file_false" and pf1.n == 1)
package.loaded.mod_preload_false = nil
local pf2 = require("mod_preload_false")
assert(pf2 ~= pf1 and pf1.n == 1 and pf2.n == 2)

print("EDGE_MODULE_RELOAD_OK", SEQ, c1(), c2(), FALSY_RUNS, FLAKY_RUNS, DOFILE_RUNS, ENV_VER, p1.src, p2.src, p3.src, pf2.n)
