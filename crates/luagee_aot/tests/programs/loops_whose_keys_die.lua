-- Loops over `pairs` that remove the key they are at and forget it, while the list part of their table grows or moves:
-- they go on from there all the same, also when nothing but the loop itself knows the key any more.
local function filled(count)
  local t = {}
  for i = 1, count do t[{}] = i end
  return t
end

local function removing(t, grows)
  local rounds, sum = 0, 0
  for k, v in pairs(t) do
    t[k] = nil
    rounds, sum = rounds + 1, sum + v
    local garbage = { rounds }
    if rounds <= grows then t[rounds] = 0 end
    garbage = { garbage }
  end
  return rounds, sum
end
for _, count in ipairs({ 3, 5, 20, 100 }) do
  for _, grows in ipairs({ 0, 1, 2, 5, 9 }) do
    print(count, grows, removing(filled(count), grows))
  end
end

-- New objects take the places of the dead ones at once, and come into the table that the loop is in.
local function replacing(t, others)
  local rounds, sum = 0, 0
  for k, v in pairs(t) do
    t[k] = nil
    k = nil
    rounds, sum = rounds + 1, sum + v
    others[rounds] = { rounds }
    if rounds % 7 == 1 then t[others[rounds]] = 0 end
    if rounds <= 6 then t[#t + 1] = 0 end
    others[rounds] = { others[rounds] }
  end
  return rounds, sum
end
print("replacing", replacing(filled(20), {}))
print("replacing", replacing(filled(50), {}))

-- Two loops over one table, and one that a coroutine goes on with.
local function nested(t)
  local text = ""
  for a, x in pairs(t) do
    if x > 0 then
      t[a] = nil
      a = nil
      t[#t + 1] = 0
      for b, y in pairs(t) do
        if y % 3 == 0 then t[b] = nil end
        b = { y }
      end
      text = text .. x .. " "
    end
  end
  return text
end
print("nested", nested(filled(12)))

local function suspended(t)
  return coroutine.wrap(function()
    for k, v in pairs(t) do
      t[k] = nil
      k = nil
      t[#t + 1] = 0
      coroutine.yield(v)
    end
  end)
end
local text = ""
for v in suspended(filled(9)) do
  local garbage = { {}, {} }
  text = text .. v .. " "
end
print("suspended", text)
