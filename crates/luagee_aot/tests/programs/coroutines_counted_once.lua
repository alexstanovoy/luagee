-- What a coroutine takes is counted once, and given back once, however many collections it lives through.
local function inner(a) coroutine.yield(a) return a end
local function outer(a) return pcall(inner, a) end
local function quick(a, waits) if waits then coroutine.yield() end return a end
local begun, asleep = {}, {}
for i = 1, 2000 do
  begun[i] = coroutine.create(quick)
  asleep[i] = coroutine.create(outer)
  assert(coroutine.resume(asleep[i], i))
end
collectgarbage()
collectgarbage()
local before = collectgarbage("count")
for i = 1, 2000 do assert(coroutine.resume(begun[i], i)) end
local first = collectgarbage("count")
for i = 1, 2000 do assert(coroutine.resume(asleep[i])) end
local second = collectgarbage("count")
collectgarbage()
local after = collectgarbage("count")
print(#begun, first - before < 100, #asleep, after - second < 100)
