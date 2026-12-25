-- Built-in modules (`table.*`, `string.buffer`) win over files beside the program unless preloaded,
-- and a module reading its own `package.loaded` entry while loading sees the function sentinel.
local tnew = require("table.new")
print("builtin_table_new", type(tnew(1, 2)), type(table.new(1, 2)))

local sbuf = require("string.buffer")
print("builtin_string_buffer", type(sbuf.new()))

-- `package.preload` still overrides both built-ins and files when the entry is unloaded.
package.loaded["table.new"] = false
package.preload["table.new"] = function()
  return function() return "from_preload_new" end
end
print("preload_table_new", require("table.new")())

package.loaded["string.buffer"] = false
package.preload["string.buffer"] = function()
  return { new = function() return "from_preload_buffer" end }
end
print("preload_string_buffer", require("string.buffer").new())

-- A module reading its own `package.loaded` entry while loading gets the function sentinel, not a table.
local sr = require("self_read")
print("self_read_done", sr.state, require("self_read").state)

-- Cyclic `require` never returns the sentinel (including when evaluated via `Op::Module`).
local ok, err = pcall(function() return require("cyc_a") end)
print("cycle", ok, err:match("loop or previous error loading module 'cyc_a'"), package.loaded.cyc_a)
