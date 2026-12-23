-- Modules that require each other: the second one finds the first unfinished.
print(pcall(require, "first"))
print(pcall(require, "first"))
print(pcall(require, "second"))
print(package.loaded.first, package.loaded.second)
local ok, message = pcall(function() return require("again.itself") end)
print(ok, message)
print((pcall(require, "patient")))
print(require("patient").other.name, require("impatient").name)
print(pcall(require, "fails"))
package.loaded.fails = nil
print(pcall(require, "fails"))
Fixed = true
print(pcall(require, "fails"))
-- One that waits for somebody else while it loads can't.
print(coroutine.resume(coroutine.create(function() return require("waits") end)))
print(coroutine.resume(coroutine.create(function() return require("waits") end)))
package.loaded.first = "set by hand"
print(require("first"), (require("first")))
package.loaded.string = { name = "not the library" }
print(require("string").name, string.name)
local by_name = "impa" .. "tient"
package.loaded[by_name] = { name = "replaced" }
print(require("impatient").name)
package.loaded.impatient = nil
print(require("impatient").name)
print(require("silent"), require("silent"), require("silent_but_there").text)
