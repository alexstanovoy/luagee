-- expect: ok 5
-- Non-resumable native boundaries (string.format __tostring, load reader, print __tostring,
-- string.buffer put __tostring, and __gc finalizer) must cleanly reject coroutine.yield without
-- corrupting thread or VM state.
local rejected = 0

local function expect_boundary(fn)
    local co = coroutine.create(fn)
    local ok, msg = coroutine.resume(co)
    assert(not ok, "expected yield boundary error")
    assert(coroutine.status(co) == "dead", "expected dead coroutine")
    assert(
        type(msg) == "string" and msg:find("attempt to yield across metamethod/C-call boundary", 1, true),
        "unexpected error: " .. tostring(msg)
    )
    rejected = rejected + 1
end

expect_boundary(function()
    string.format("%s", setmetatable({}, {
        __tostring = function() coroutine.yield("fmt") return "x" end,
    }))
end)

expect_boundary(function()
    assert(load(function() coroutine.yield("load") return nil end))
end)

expect_boundary(function()
    print(setmetatable({}, {
        __tostring = function() coroutine.yield("print") return "x" end,
    }))
end)

expect_boundary(function()
    local sb = require("string.buffer")
    local b = sb.new()
    b:put(setmetatable({}, {
        __tostring = function() coroutine.yield("buf") return "x" end,
    }))
end)

expect_boundary(function()
    local p = newproxy(true)
    getmetatable(p).__gc = function() coroutine.yield("gc") end
    p = nil
    collectgarbage("collect")
end)

print(rejected)
