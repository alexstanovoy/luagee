-- A finalizer of the host changes what a loop goes by while that runs. When it does so nobody can tell, only what is so
-- before and after.
local where, most = ...
local speed = { value = 2, name = "slow" }
Make(speed)
local function twice() return speed.value * 2 end
local loops = {}
-- It runs where the next object is made.
function loops.made()
  local before = speed.value * 2
  for i = 1, most do
    Make()
    local now = speed.value * 2
    if now ~= before then return before, now, twice(), speed.name, speed.more end
  end
end
-- It runs where the host is asked for what it always says. `late`: it ran, and what was read after that is as before.
function loops.asked()
  local before = speed.value * 2
  for i = 1, most do
    local folder = Folder()
    local now = speed.value * 2
    local late = Make(true) and now == before
    if late or now ~= before then return before, now, twice(), speed.name, speed.more, folder, late end
    Make()
  end
end
return loops[where]()
