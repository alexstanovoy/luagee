-- expect: ok
-- contract: in_contract
-- Module resolution parity between FolderLoader (interpreter & open runtime) and AOT Folders:
-- 1. require("sub") must NOT silently resolve sub/init.lua when sub.lua does not exist.
-- 2. require("sub.init") resolves sub/init.lua.
-- 3. Dotted module chunk names use slashed path ("@sub/boom") in debug.getinfo and error prefixes.

local ok_sub, err_sub = pcall(require, "sub")
assert(not ok_sub, "require('sub') must not resolve sub/init.lua")
assert(tostring(err_sub):find("module 'sub' not found", 1, true) ~= nil)

local init_mod = require("sub.init")
assert(init_mod.src == "sub_init")

local boom = require("sub.boom")
assert(boom.source == "@sub/boom", "expected @sub/boom, got " .. tostring(boom.source))
assert(boom.short_src == "sub/boom", "expected sub/boom, got " .. tostring(boom.short_src))

local ok_fail, err_fail = pcall(boom.fail)
assert(not ok_fail)
assert(tostring(err_fail):find("sub/boom:6: dotted_boom", 1, true) ~= nil, tostring(err_fail))

-- 4. Distinct module name spellings resolving to the same file execute independently with isolated state.
local c_dot = require("sub.counter")
local c_slash = require("sub/counter")
assert(not rawequal(c_dot, c_slash), "sub.counter and sub/counter must not share module state")
assert(c_dot.bump() == 1 and c_dot.bump() == 2)
assert(c_dot.count() == 2 and c_slash.count() == 0)
assert(c_dot.name == "sub.counter" and c_slash.name == "sub/counter")
assert(not rawequal(package.loaded["sub.counter"], package.loaded["sub/counter"]))

-- 5. Trailing-dot module names normalize via ModuleName identically to FolderLoader.
local c_trail = require("sub.counter.")
assert(not rawequal(c_trail, c_dot) and not rawequal(c_trail, c_slash))
assert(c_trail.count() == 0 and c_trail.name == "sub.counter.")

print("EDGE_MODULE_RESOLUTION_OK", ok_sub, init_mod.src, boom.source, err_fail, c_dot.count(), c_slash.count(), c_trail.count())
