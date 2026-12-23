-- A function under way that nothing holds any more is still there for `debug.getinfo` and `debug.traceback`.

local trash = {}
local function collect()
    collectgarbage()
    for i = 1, 80 do trash[i] = function(a) return a end end
    collectgarbage()
end
local function inspect()
    collect()
    local info = debug.getinfo(2, "Slnf")
    return info and info.what, info and info.linedefined, info and type(info.func)
end
local function factory()
    return function() local what, line, kind = inspect() return what, line, kind end
end
for i = 1, 4 do print(i, factory()()) end

local function trace() collect() return (debug.traceback("trace")) end
local function deeper()
    return function() local text = trace() return text end
end
for _ = 1, 2 do print(deeper()()) end

-- In a coroutine that waits while others are made.
for i = 1, 3 do
    local co = coroutine.create(function()
        local inner = function() coroutine.yield("waits") return (inspect()) end
        inner = inner()
        return inner
    end)
    print(coroutine.resume(co))
    collect()
    print(debug.traceback(co, "suspended " .. i))
    print(coroutine.resume(co))
end
