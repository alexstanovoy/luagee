-- A chunk with globals of its own that defines closures without reading _G.
count = 0
local step = 1

function Bump(n)
  local delta = step
  if n == 2 then
    delta = 2
  elseif n == 5 then
    delta = 5
  elseif n == 10 then
    delta = 10
  end
  count = count + delta
  return count
end
