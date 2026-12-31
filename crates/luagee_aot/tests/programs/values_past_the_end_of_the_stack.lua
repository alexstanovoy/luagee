-- Functions give back all they were given, more than there was room for on the stack.
local function plain(...) return ... end
local function framed(...) local kept = { 1 } local one = kept[1] return ... end
local function chosen(...) return select(1, ...) end
local function fewer(...) return select(3, ...) end
local function on(...) return plain(...) end
local function after(...) return "after", ... end
local function deeper(n, ...) if n == 0 then return ... end return deeper(n - 1, ...) end
local function guarded(...) return pcall(plain, ...) end
local function paused(...) return coroutine.yield(...) end
local function ends(name, ...)
  local count = select("#", ...)
  print(name, count, (...), (select(count, ...)))
end
for _, count in ipairs({ 3, 400, 600, 1000, 1500, 7000 }) do
  local list = {}
  for i = 1, count do list[i] = i end
  ends("plain", plain(unpack(list)))
  ends("framed", framed(unpack(list)))
  ends("chosen", chosen(unpack(list)))
  ends("fewer", fewer(unpack(list)))
  ends("on", on(unpack(list)))
  ends("after", after(unpack(list)))
  ends("deeper", deeper(20, unpack(list)))
  ends("guarded", guarded(unpack(list)))
  local own = coroutine.wrap(paused)
  ends("paused", own(unpack(list)))
  ends("paused", own(unpack(list)))
end
