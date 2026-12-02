-- expect: limit memory
local p = newproxy(true) getmetatable(p).__gc = function(o) for i = 1, 100 do newproxy(o) end end p = nil while true do collectgarbage() end
