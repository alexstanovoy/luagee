-- Table key iteration order, tombstones, mixed keys, and next() validation in closed and open mode.
local function dump(t)
  local out = {}
  for k, v in pairs(t) do
    out[#out + 1] = tostring(k) .. "=" .. tostring(v)
  end
  return table.concat(out, " ")
end

-- Branch-dependent field insertion order.
local function build(flip)
  local t = {}
  if false then t.b = 0 end
  if flip then
    t.c = 3; t.b = 2; t.a = 1
  else
    t.a = 1; t.b = 2; t.c = 3
  end
  return t
end

local f1, f2 = build(false), build(true)
print("branch_1", dump(f1))
print("branch_2", dump(f2))

-- Deleted and re-inserted keys: tombstone reuse before rehash vs move-to-end after rehash.
local d1 = { a = 1, b = 2, c = 3 }
d1.a = nil
d1.d = 4
d1.a = 5
print("reuse", dump(d1))

local d2 = { a = 1, b = 2 }
d2.a = nil
d2.c = 3; d2.d = 4; d2.e = 5
d2.a = 9
print("rehash", dump(d2))

-- Mixed array, slotted-style string, and non-string hash keys.
local m = { 10, 20, a = 1 }
m[1.5] = 2
m.b = 3
m[true] = 4
m.c = 5
print("mixed", dump(m))

-- Never-set key vs deleted key in next().
local g = { a = 1 }
if false then g.ghost = 1 end
g.gone = 2
g.gone = nil
g.b = 3
local ok_ghost = pcall(next, g, "ghost")
local ok_gone, nk, nv = pcall(next, g, "gone")
print("next_check", ok_ghost, ok_gone, nk, nv)
