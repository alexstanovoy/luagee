-- Run by a case of `unset.lua`, by a name that is only known when that runs.
local shape = {}
shape.name = "square"
shape.style = "hard"
shape.corners = { 4 }
function shape.area(r) return 4 * r * r end
return shape
