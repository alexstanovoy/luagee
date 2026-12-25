-- `package.loaded[name] = false` counts as unloaded, and a module may leave `false` there itself.
package.preload.quiet = function() end
local function name(text) return text .. ("x"):rep(#tostring(1) - 1) end
print("first", require("quiet"))
package.loaded.quiet = false
print("reloaded_exact", pcall(require, "quiet"))
package.loaded.quiet = false
print("reloaded", pcall(require, name("quiet")))
print("after", package.loaded.quiet)

-- Setting `false` before the first `require` still runs the loader and yields `true`.
local runs = 0
package.preload.counted = function()
  runs = runs + 1
end
package.loaded.counted = false
print("counted1", require("counted"), runs, package.loaded.counted)
package.loaded.counted = false
print("counted2", require("counted"), runs, package.loaded.counted)
package.loaded.counted = nil
print("counted3", require("counted"), runs, package.loaded.counted)
print("cached", require("counted"), runs)

-- A module that stores `false` in `package.loaded` returns `false` and loads again next time.
local falsy_runs = 0
package.preload.falsy = function()
  falsy_runs = falsy_runs + 1
  package.loaded.falsy = false
end
print("falsy1", require("falsy"), falsy_runs, package.loaded.falsy)
print("falsy2", require("falsy"), falsy_runs, package.loaded.falsy)

-- A module that returns `false` directly returns `false` and loads again next time.
local ret_false_runs = 0
package.preload.ret_false = function()
  ret_false_runs = ret_false_runs + 1
  return false
end
print("ret_false1", require("ret_false"), ret_false_runs, package.loaded.ret_false)
print("ret_false2", require("ret_false"), ret_false_runs, package.loaded.ret_false)

-- Conditional `false` vs truthy value stored by a loader returning nothing.
local toggle = false
package.preload.toggle = function()
  toggle = not toggle
  if toggle then
    package.loaded.toggle = false
  else
    package.loaded.toggle = "ready"
  end
end
print("toggle1", require("toggle"), package.loaded.toggle)
print("toggle2", require("toggle"), package.loaded.toggle)
print("toggle3", require("toggle"), package.loaded.toggle)

-- Preloaded loader returning a non-nil value after `package.loaded` was set to `false`.
local val_runs = 0
package.preload.val = function()
  val_runs = val_runs + 1
  return val_runs * 10
end
package.loaded.val = false
print("val1", require("val"), package.loaded.val)
package.loaded.val = false
print("val2", require("val"), package.loaded.val)

-- A loader that clears `package.loaded[name] = nil` and returns nothing yields `nil` (not `true`).
local clear_runs = 0
package.preload.clearer = function()
  clear_runs = clear_runs + 1
  package.loaded.clearer = nil
end
local r1 = require("clearer")
print("clearer1", r1, r1 == nil, clear_runs, package.loaded.clearer)
local r2 = require("clearer")
print("clearer2", r2, r2 == nil, clear_runs, package.loaded.clearer)

-- A computed stem beginning like `table.` does not make `table.new` or `table.clear` appear non-nil.
local which = #tostring(1)
package.preload.t1 = function() return "plug1" end
print("stem_t", require("t" .. which))
print("table_nil_stem", table.new == nil, table.clear == nil)
if table.clear then print("has_clear") else print("no_clear") end

local missing = "nope" .. (""):rep(#tostring(1) - 1)
print("pcall_table_stem", (pcall(require, "table." .. missing)))
print("table_nil_pcall", table.new == nil, table.clear == nil)

-- `package.preload` replacements take precedence over built-in extensions and unloaded global libraries.
package.preload["table.new"] = function() return "poly_new" end
print("preload_table_new", require("table.new"), table.new == nil)

package.preload["string.buffer"] = function() return "poly_buf" end
print("preload_buffer", require("string.buffer"))

local function fake_math()
  return { pi = "mine" }
end
print("fake_math_direct", fake_math().pi)
package.loaded.math = false
package.preload.math = fake_math
print("preload_math", require("math").pi)
