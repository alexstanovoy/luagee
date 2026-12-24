-- A table of the program's own in the place of `package.loaders`: `require` asks who is in there, for a module whose name
-- was known when the program was compiled, too.
local asked = 0
package.loaders = {
  function(name) return "\n\tasked for " .. name end,
  function(name)
    asked = asked + 1
    return asked < 3 and function(...) return { name = name, given = select("#", ...) } end or nil
  end,
}
local first = require("some.module")
print(first.name, first.given, asked, require("some.module") == first, package.loaded["some.module"] == first)
print(require("another").name, asked)
print(select(2, pcall(function() return require("third") end)))
package.loaders = nil
print(pcall(function() return require("third") end))
