-- expect: limit memory
local hoard = {} local p = newproxy(true) getmetatable(p).__gc = function() local i = 1 while true do hoard[i] = string.rep("X", 2048) .. i i = i + 1 end end p = nil collectgarbage()
