-- Files of which the program knows how their names begin, and a run the rest. A name that is no text may have a
-- metamethod that makes any path of it.
local first = ...
local ways = {}
function ways.runs(name) return dofile(Folder() .. "/sub_" .. name) end
function ways.asks(name) return require(Folder() .. ".sub_" .. name) end
function ways.keeps(name)
  local path = Folder() .. "/sub_" .. name
  local kept = { path = path }
  return dofile(kept.path)
end
function ways.tries(name)
  local _, made = pcall(dofile, Folder() .. "/sub_" .. name)
  return made
end
for _, way in pairs(ways) do assert(way(first).name == first) end
return ways
