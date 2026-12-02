-- expect: error attempt to yield
local co = coroutine.create(function() local p = newproxy(true) getmetatable(p).__gc = function() coroutine.yield(1) end p = nil collectgarbage() end) local ok, err = coroutine.resume(co) if not ok then error(err) end
