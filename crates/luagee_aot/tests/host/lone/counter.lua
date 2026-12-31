-- Each run has a count of its own.
local count = 0
local made = {}
function made.add(n)
  count = count + n
  return count
end
return made
