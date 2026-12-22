-- A loop made with `goto` is a loop: it collects what it no longer needs, and keeps what its next round reads.
local LIMIT = 20000

local function garbage(rounds)
  local i, last = 0, nil
  ::top::
  i = i + 1
  last = { i, { i }, tostring(i) .. "-text long enough not to be packed into its value" }
  if i < rounds then goto top end
  return i, last[2][1], #last[3]
end
print("garbage", garbage(300000), collectgarbage("count") < LIMIT)

-- `early` is read before the call that collects, and again in the next round.
local function read_early(rounds)
  local early, i, sum = { value = 1, inner = { 2 } }, 0, 0
  ::top::
  sum = sum + early.value + early.inner[1]
  i = i + 1
  local other = {}
  for k = 1, 20 do other[k] = { k, tostring(k + i) } end
  sum = sum + #other + other[20][1]
  if i < rounds then goto top end
  return sum
end
print("early", read_early(5000))

-- A new object for each round, held by a variable declared before the loop.
local function replaced(rounds)
  local held, i, sum = { 0 }, 0, 0
  ::top::
  local before = held[1]
  held = { before + i, { "x" .. i } }
  i = i + 1
  sum = (sum + #held[2][1]) % 1000003
  if i < rounds then goto top end
  return held[1], held[2][1], sum
end
print("replaced", replaced(50000))

local function continues()
  local out = {}
  for i = 1, 10 do
    local kept = { i }
    if i % 3 == 0 then goto continue end
    for j = 1, 3 do
      if j == 2 then goto next end
      if i == 8 then goto continue end
      out[#out + 1] = kept[1] * 10 + j
      ::next::
    end
    out[#out + 1] = "end" .. i
    ::continue::
  end
  return table.concat(out, " ")
end
print("continues", continues())

local function nested(rounds)
  local i, log = 0, {}
  ::outer::
  i = i + 1
  do
    local j = 0
    ::inner::
    j = j + 1
    local pair = { i, j }
    if j < i then
      log[#log + 1] = pair[1] .. ":" .. pair[2]
      goto inner
    end
  end
  if i < rounds then goto outer end
  return #log, log[1], log[#log]
end
print("nested", nested(5))
print("nested", nested(300))

-- Several labels in one block are the states of a machine.
local function machine(text)
  local at, words, numbers, start = 1, {}, {}, 1
  ::space::
  if at > #text then goto done end
  start = at
  if text:sub(at, at):match("%a") then goto word end
  if text:sub(at, at):match("%d") then goto number end
  at = at + 1
  goto space
  ::word::
  at = at + 1
  if text:sub(at, at):match("%a") then goto word end
  words[#words + 1] = { text = text:sub(start, at - 1) }
  goto space
  ::number::
  at = at + 1
  if text:sub(at, at):match("%d") then goto number end
  numbers[#numbers + 1] = { value = tonumber(text:sub(start, at - 1)) }
  goto space
  ::done::
  local out = {}
  for i, w in ipairs(words) do out[i] = w.text end
  for _, n in ipairs(numbers) do out[#out + 1] = n.value end
  return table.concat(out, ",")
end
print("machine", machine("one 22 three4 five 66"))
local long = {}
for i = 1, 3000 do long[i] = (i % 2 == 0 and "word" or "") .. i end
print("machine", #machine(table.concat(long, " ")))

-- Closures made in each round own the variables of that round.
local function closures()
  local made, i = {}, 0
  ::top::
  do
    local own = i
    made[#made + 1] = function() own = own + 1; return own end
  end
  i = i + 1
  if i < 4 then goto top end
  made[1]()
  return made[1](), made[2](), made[3](), made[4]()
end
print("closures", closures())

-- The same at the top of the program, where locals may be captured.
local count, kept = 0, {}
local function note(t) kept[count % 7 + 1] = t end
::again::
count = count + 1
note({ count, { count } })
if count < 200000 then goto again end
print("top", count, kept[1][1], kept[7][2][1], collectgarbage("count") < LIMIT)

-- Inside a coroutine.
local co = coroutine.wrap(function(n)
  local i = 0
  local state = { sum = 0 }
  ::top::
  i = i + 1
  state.sum = state.sum + coroutine.yield({ i, state.sum })[1]
  if i < n then goto top end
  return { "end", state.sum }
end)
local got = co(2000)
while got[1] ~= "end" do got = co({ got[1] * 2, {} }) end
print("coroutine", got[1], got[2])

-- A function that calls itself in tail position goes around too.
local function again(n, held)
  if n == 0 then return held[1], held[2][1] end
  return again(n - 1, { held[1] + 1, { n } })
end
print("tail", again(300000, { 0 }))
print(collectgarbage("count") < LIMIT)
