-- `module` puts a chunk into a table of its own; `package.preload` and `package.loaded` say what `require` gives.
local assert, print, pcall, setfenv, package, require, G = assert, print, pcall, setfenv, package, require, _G
module"A.b.c"; x = 1
module"A.b"; y = 2
print(G.A.b.c.x, G.A.b.y, G.A.b.c == c, _NAME, G.A.b.c._NAME, _PACKAGE, G.A.b.c._PACKAGE)
module("A.b.c", package.seeall); x = x + 1
print(x, A.b.c.x, _M == A.b.c)
module("A", function(m) m.from_option = 3 end); z = 4
setfenv(1, G)
print(A.from_option, A.z, z)
A.flat = 5
print(pcall(function() module("A.flat.x") end))
print(pcall(function() module(nil) end))
print(package.loaded["A.b"] == A.b, package.loaded["A.b.c"] == A.b.c)
package.loaded.mine = {z = 9}
local function make() module("mine"); w = 3 end
make()
print(package.loaded.mine.z, package.loaded.mine.w, mine)
do
  local p = package
  package = {}
  p.preload.pl = function(...)
    module(...)
    function add_twenty(x) return x + 20 end
  end
  require"pl"
  assert(require"pl" == pl)
  package = p
end
print(pl.add_twenty(5), pl == package.loaded.pl)
package.preload.value = function(name) return {name = name} end
print(require("value").name, require("value") == require("value"))
package.loaded.value = nil
print(require("value").name)
print(pcall(require, "not.there"))
