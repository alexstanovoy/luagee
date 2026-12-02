-- expect: error C stack overflow
local p = newproxy(true) getmetatable(p).__gc = function(o) newproxy(o) collectgarbage() end p = nil collectgarbage()
