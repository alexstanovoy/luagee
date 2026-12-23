-- `require` with the program's own loaders, and `module`.
local suffix = " --" .. tostring(1)
local function load_source(text, name) return assert(loadstring(text .. suffix, name)) end

print(#package.loaders, type(package.loaders[1]), type(package.loaders[2]), type(package.loaded), type(package.preload))
package.preload.made = function(name) return { name = name } end
print(require("made").name, require("made") == require("made"), package.loaded.made == require("made"))
package.preload["loaded " .. #suffix] = load_source("local name = ... return { name = name, from = 'loaded code' }")
print(require("loaded " .. #suffix).name, require("loaded " .. #suffix).from)
table.insert(package.loaders, function(name)
  if name:sub(1, 5) == "magic" then return load_source("return { magic = ... }") end
  return "\n\tno magic for '" .. name .. "'"
end)
print(require("magic." .. #suffix).magic)
print(pcall(require, "nothing" .. #suffix))
table.insert(package.loaders, 1, load_source("local name = ... if name == 'first' then return function() return 'by the first' end end"))
print(require("fir" .. "st"), select(2, pcall(require, "other" .. #suffix)))

-- What a module returns, or leaves.
package.preload.nothing = function() end
print(require("nothing"), package.loaded.nothing)
package.preload["false"] = function() return false end
print(require("false"), package.loaded["false"])
package.preload.itself = function(name) package.loaded[name] = "set by itself" end
print(require("itself"))
package.preload.fails = function() error("while loading") end
print(pcall(require, "fails"))
print(pcall(require, "fails"))
package.preload.loop = function() return require("loop") end
print(pcall(require, "loop"))

-- `module`, called by a chunk.
load_source("module('mod.a', package.seeall) x = 5 function get() return x, print ~= nil end")()
print(mod.a.x, mod.a.get())
print(package.loaded["mod.a"] == mod.a, mod.a._NAME, mod.a._PACKAGE, mod.a._M == mod.a, x)
load_source("module('mod.b') y = 1")()
print(mod.b.y, mod.b.print, mod.a.x)
load_source("local before = ... module('mod.a') z = before", "=again")("added")
print(mod.a.z, mod.a.x)
taken = 1
print(pcall(load_source("module('taken')", "=chunk")))

-- Loaders gone.
local loaders = package.loaders
package.loaders = nil
print(pcall(require, "any" .. #suffix))
package.loaders = {}
print(pcall(require, "any" .. #suffix))
package.loaders = loaders
print(require("made").name)
