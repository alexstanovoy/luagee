limit = 10
local total = 0
local made = {}
function made.read(n)
  total = total + n
  return total
end
function made.limit() return limit end
function above(n) return n > limit and n - limit or 0 end
return made
