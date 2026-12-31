-- With globals of its own: what it puts under the names of the host's functions is what it finds there from then on.
local before, own = Folder(), Folder
local part, asked = dofile("scripts/part"), require("scripts.part")
function Folder() return own() .. "/deeper" end
function require(name) return { size = #name } end
function dofile(name) return { name = name, size = 1 } end
local after = dofile("scripts/part")
return before, part.name, asked.size, Folder(), after.name, after.size, require("scripts.part").size
