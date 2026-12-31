-- Run by a case of `unset.lua`, by a name that is only known when that runs.
local shape = {}
shape.name = "round"
shape.style = "soft"
shape.corners = { 1, 3, 1 }
function shape.area(r) return 3 * r * r end
return shape
