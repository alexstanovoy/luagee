-- Functions that give back all they are given.
local function plain(...) return ... end
local function framed(...)
  local kept = { 1 }
  local one = kept[1]
  return ...
end
local function chosen(...) return select(1, ...) end
plain(1, 2)
framed(1, 2)
chosen(1, 2)
return plain, framed, chosen
