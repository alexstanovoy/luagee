-- The program calls a function once, and gives it away: whoever has it may call it any number of times, and it runs as
-- compiled each time. Every case is a program of its own, after these lines.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end
local sums = "local f = ... local sum = 0 for i = 1, 5 do sum = sum + f(i) end return sum"

--- a function is an argument of unknown code
local function twice(x) local t = { x } return t[1] * 2 end
print(twice(1), run(sums, twice), run(sums, twice))

--- a global function is called by its name
function twice(x) local t = { x } return t[1] * 2 end
print(twice(1), run("local sum = 0 for i = 1, 5 do sum = sum + twice(i) end return sum"))

--- a function is in a table within a table that is given away
local function twice(x) local t = { x } return t[1] * 2 end
local library = { numbers = { twice = twice } }
print(library.numbers.twice(1), run("local f = (...).numbers.twice return f(2) + f(3) + (...).numbers.twice(4)", library))

--- a function is what another one gives
local function twice(x) local t = { x } return t[1] * 2 end
local function give() return "twice", twice end
print(twice(1), run("local _, f = (...)() return f(2) + f(3)", give))

--- a function comes out of a coroutine
local function twice(x) local t = { x } return t[1] * 2 end
local resume = coroutine.wrap(function() coroutine.yield(twice) end)
print(twice(1), run("local f = (...)() return f(2) + f(3)", resume))

--- a function is raised as an error
local function twice(x) local t = { x } return t[1] * 2 end
print(twice(1), run("local _, f = pcall(...) return f(2) + f(3)", function() error(twice) end))

--- a function is among the globals of another one
local function twice(x) local t = { x } return t[1] * 2 end
local function other() return 1 end
setfenv(other, { twice = twice })
print(twice(1), run("local own = getfenv(...) return own.twice(2) + own.twice(3)", other))

--- a function is in a module that others may require
local function twice(x) local t = { x } return t[1] * 2 end
package.loaded.numbers = { twice = twice }
print(twice(1), run("local numbers = require('numbers') return numbers.twice(2) + numbers.twice(3)"))

--- a function is one more of the library
function string.twice(s) local t = { s, s } return t[1] .. t[2] end
print(string.twice("a"), run("return ('b'):twice() .. ('c'):twice()"))

--- a function is stored in a table that unknown code made
local function twice(x) local t = { x } return t[1] * 2 end
local made = run("local made = {} return { made = made, sum = function() return made.f(2) + made.f(3) end }")
made.made.f = twice
print(twice(1), made.sum())

--- a function is in the metatable of a userdata
local proxy = newproxy(true)
local function length(_, key) local t = { key } return #t[1] end
getmetatable(proxy).__index = length
print(length(proxy, "one"), run("local proxy = ... return proxy.two + proxy.three", proxy))

--- a function is in the metatable of what a buffer decodes
local function length(_, key) local t = { key } return #t[1] end
local meta = { __index = length }
local buffer = require("string.buffer").new({ metatable = { meta } })
buffer:encode(setmetatable({}, meta))
print(length({}, "one"), run("local decoded = (...):decode() return decoded.two + decoded.three", buffer))

--- a function that calls another one once is called again
local function inner(x) local t = { x } return t[1] * 2 end
local function outer(x) return inner(x) + 1 end
print(outer(1), run(sums, outer))

--- a function whose variables others share is called again
local count, log = 0, {}
local function note(x) count = count + x log[#log + 1] = count return count end
print(note(1), run(sums, note), count, #log)
print(run("local f = ... f(1) return f(1)", note), count, table.concat(log, " "))
