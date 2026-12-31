-- What the program sees of the calls under way, whatever the host called before and kept to itself.
local how = ...

local function raises() error("inner") end
local function panics() Fail() end
local kept = raises
if how == "panics" then kept = panics end

local function seen()
  local levels = 0
  while debug.getinfo(levels + 1) do levels = levels + 1 end
  return levels .. debug.traceback(" calls")
end

local function handler(message) return debug.traceback(message) end

local later = After(kept, seen)
local _, own = xpcall(function() Instead(kept) end, handler)
Attempt(raises)
return later, own, (seen())
