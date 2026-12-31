local total, log = 0, {}
local made = {}
function made.add(n)
  total = total + n
  log[#log + 1] = total
  return total
end
function made.log() return table.concat(log, ",") end
return made
