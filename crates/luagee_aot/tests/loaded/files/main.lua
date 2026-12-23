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
local own = setfenv(loadfile(named("parts/globals")), { print = print })
own()
print(set_by_a_file, getfenv(own).set_by_a_file)
print(coroutine.wrap(function() return dofile(named("parts/pausing")) end)())
