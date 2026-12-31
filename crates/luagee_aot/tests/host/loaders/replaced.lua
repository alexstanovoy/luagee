-- The compiler is told what some functions of the host do: which text one gives, and that others load files. Whoever puts
-- another function where the program looks for one of them gets that called, and what it gives.
local where, asks, runs = Folder, require, dofile
local held = { where = Folder, asks = require, runs = dofile }
local ways, given = {}, {}

ways["global where"] = function()
  local folder = Folder()
  if folder == "scripts" then return "as told" end
  return "not " .. folder .. #folder
end
ways["global asks"] = function()
  local made = require("scripts.part")
  if made.name == "part" and made.size == 3 then return "as told" end
  return "not " .. made.name .. made.size
end
ways["global runs"] = function()
  local made = dofile("scripts/part")
  if made.name == "part" and made.size == 3 then return "as told" end
  return "not " .. made.name .. made.size
end
ways["field where"] = function()
  local folder = held.where()
  if folder == "scripts" then return "as told" end
  return "not " .. folder .. #folder
end
ways["field asks"] = function()
  local made = held.asks("scripts.part")
  if made.name == "part" and made.size == 3 then return "as told" end
  return "not " .. made.name .. made.size
end
ways["field runs"] = function()
  local made = held.runs("scripts/part")
  if made.name == "part" and made.size == 3 then return "as told" end
  return "not " .. made.name .. made.size
end
ways["variable where"] = function()
  local folder = where()
  if folder == "scripts" then return "as told" end
  return "not " .. folder .. #folder
end
ways["variable asks"] = function()
  local made = asks("scripts.part")
  if made.name == "part" and made.size == 3 then return "as told" end
  return "not " .. made.name .. made.size
end
ways["variable runs"] = function()
  local made = runs("scripts/part")
  if made.name == "part" and made.size == 3 then return "as told" end
  return "not " .. made.name .. made.size
end
-- Strangers call these with functions of their own, and the program with those of the host.
given["argument where"] = function(own)
  local folder = own()
  if folder == "scripts" then return "as told" end
  return "not " .. folder .. #folder
end
given["argument asks"] = function(own)
  local made = own("scripts.part")
  if made.name == "part" and made.size == 3 then return "as told" end
  return "not " .. made.name .. made.size
end
given["argument runs"] = function(own)
  local made = own("scripts/part")
  if made.name == "part" and made.size == 3 then return "as told" end
  return "not " .. made.name .. made.size
end

local function keep(first, second, third) where, asks, runs = first, second, third end
keep(Folder, require, dofile)
-- Only strangers can get at this.
function Rest() return given, held, keep end
for name, way in pairs(ways) do assert(way() == "as told", name) end
assert(given["argument where"](Folder) == "as told")
assert(given["argument asks"](require) == "as told")
assert(given["argument runs"](dofile) == "as told")
return ways
