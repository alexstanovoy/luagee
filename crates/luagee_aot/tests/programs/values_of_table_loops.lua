-- The values a loop over a table gives are never nil, however it is written; what the loop does to its variables is.
local list = { 3, 1, 4, 1, 5, nil, 2 }
local names = { a = 1, b = 2, c = 3 }

local function sum(t)
  local total = 0
  for _, v in pairs(t) do total = total + v end
  for _, v in next, t do total = total + v end
  for _, v in next, t, nil do total = total + v end
  for _, v in ipairs(t) do total = total + v end
  return total
end
print(sum(list), sum(names), sum({}))

-- A variable the body sets to nil.
local kept = 0
for k, v in pairs(list) do
  if v > 3 then v = nil end
  if v then kept = kept + v elseif not v then kept = kept + 100 * k end
end
for i, v in ipairs(list) do
  if v == 1 then v = nil end
  kept = kept + (v or 1000 * i)
end
print(kept)

-- One that a function made in the loop sets to nil.
local readers = {}
for k, v in next, list do
  readers[#readers + 1] = function(drop)
    if drop then v = nil end
    return v == nil and "gone" or v
  end
end
for i, read in ipairs(readers) do print(i, read(), read(i % 2 == 0), read()) end

-- Values removed while the loop runs, tables in tables, and a start that is not the first key.
local rows = { { 1, 2 }, { 3 }, { 4, 5, 6 }, { x = 7 } }
for i, row in next, rows do
  for k, item in next, row do
    row[k] = nil
    print(i, k, item, next(row) == nil)
  end
end
for k, v in next, list, 2 do io = (io or "") .. k .. "=" .. v .. " " end
print(io)

-- Iterators of other kinds may give nil values.
local function maybe(t, i)
  i = i + 1
  if i <= 6 then return i, t[i] end
end
local gaps = 0
for i, v in maybe, list, 0 do if v == nil then gaps = gaps + i end end
print(gaps)
local step = next
for k, v in step, names do gaps = gaps + v end
step = maybe
for i, v in step, list, 0 do gaps = gaps + (v or 0) end
print(gaps)

-- What is no table.
print(pcall(function() for k, v in next, 5 do print(k, v) end end))
print(pcall(function() for k, v in next, nil do print(k, v) end end))
print(pcall(function() for k, v in next, {}, "no key" do print(k, v) end end))
