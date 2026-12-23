-- A collection that comes by itself while a finalizer runs leaves the others waiting; one the finalizer asks for does not.
local log, held = {}, {}
local function arm(name, act)
  local user = newproxy(true)
  held[#held + 1] = user
  getmetatable(user).__gc = function()
    log[#log + 1] = name .. " begins"
    act()
    log[#log + 1] = name .. " ends"
  end
end
local function litter()
  local kept
  for i = 1, 60000 do kept = { kept and i, tostring(i) .. "x" } end
  return kept
end
local function run(act)
  arm("first", function() end)
  arm("second", act)
  arm("third", act)
  held = {}
end
run(litter)
collectgarbage()
print(table.concat(log, ", "))
log = {}
run(collectgarbage)
collectgarbage()
print(table.concat(log, ", "))
