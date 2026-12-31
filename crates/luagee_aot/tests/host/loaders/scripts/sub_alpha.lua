-- Each run has a count of its own.
local count = 0
local made = { name = "alpha" }
function made.step(n)
  count = count + 1
  return n + 1
end
function made.count() return count end
return made
