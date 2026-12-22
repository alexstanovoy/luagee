-- A key no table can have is an error as soon as its value is computed: before what is written after it.
local function say(...) print(...) return ... end
local nothing
local t = {}
print(pcall(function() return { [nil] = say("a"), say("b") } end))
print(pcall(function() return { [nothing] = say("a"), k = say("b") } end))
print(pcall(function() return { [t.none] = 1, tostring() } end))
print(pcall(function() return { [0 / 0] = say("a"), [say("b")] = 2 } end))
print(pcall(function() return { say("a"), [say(nil)] = say("b"), say("c") } end))
print(pcall(function(n) return { [n - n] = say("a"), n = nothing.x } end, math.huge))
print(pcall(function() return { [nothing] = nothing.x } end))
print(pcall(function() return { [nothing] = 1, 2, { 3 } } end))
print(pcall(function(k) return ({ [k] = say("a"), [k .. k] = say("b") }).kk end, "k"))
