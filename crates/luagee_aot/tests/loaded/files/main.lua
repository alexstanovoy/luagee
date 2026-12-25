-- Files whose names show only when the program runs. It finds them where it runs, not where it was compiled.
local function named(name) return ("%s%s"):format(name, ("x"):rep(#tostring(1) - 1)) end

local known = require("known")
print(known.name, require(named("known")) == known)
local one = require(named("parts.one"))
print(one.name, one.double(4), require(named("parts.one")) == one, package.loaded["parts.one"] == one)
print(one.known == known, seen_by_a_part)
for _, name in ipairs({ "parts.broken", "parts.failing", "parts.ring", "parts.missing", "parts/one" }) do
  local fine, message = pcall(require, named(name))
  print(name, fine, type(message) == "table" and message.name or message)
end
print(pcall(require, named("parts.failing")))
local run = loadfile(named("parts/script"))
print(run(1, 2), run(3))
print(dofile(named("parts/script")), dofile(named("known")).name, dofile(named("known")) == known)
print(loadfile(named("parts/broken")))
print(pcall(dofile, named("parts/broken")))
print(pcall(dofile, named("parts/missing")))
local own = setfenv(loadfile(named("parts/globals")), { print = print, getfenv = getfenv })
own()
print(set_by_a_file, getfenv(own).set_by_a_file)

-- A compiled module is loaded again, under the globals of whoever asks for it.
local which = require("parts.which")
print(which.who, which.globals == _G, made_by)
who = "the program"
local others = setmetatable({ who = "others" }, { __index = _G })
local again = assert(loadstring([[
  local globals, name = ...
  package.loaded[name] = nil
  setfenv(0, globals)
  local which = require(name)
  return which
]] .. (" "):rep(#tostring(1))))(others, "parts.which")
print(again.who, again.globals == others, made_by, others.made_by)
package.loaded["parts.which"] = nil
print(require("parts.which").who, require("parts.which").globals == others, made_by)
setfenv(0, _G)
package.loaded["parts.which"] = nil
print(require("parts.which").who, require("parts.which").globals == _G, made_by, others.made_by)

print(coroutine.wrap(function() return dofile(named("parts/pausing")) end)())
