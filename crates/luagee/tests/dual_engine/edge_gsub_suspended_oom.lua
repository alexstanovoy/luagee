-- expect: ok
-- limits: memory=8388608
-- contract: in_contract
-- Dropped suspended string.gsub coroutines must trigger timely GC under tight memory limits in closed mode.

local big80 = ("x"):rep(80000)
for i = 1, 300 do
    local co = coroutine.wrap(function()
        return string.gsub("ab", "%w", function(c)
            if c == "b" then
                coroutine.yield("mid")
            end
            return big80
        end)
    end)
    assert(co() == "mid")
end

local big100 = ("y"):rep(100000)
for i = 1, 200 do
    local co = coroutine.wrap(function()
        return string.gsub("ab", "%w", function(c)
            if c == "b" then
                coroutine.yield("mid2")
            end
            return big100
        end)
    end)
    assert(co() == "mid2")
end

-- Control: completed yielding gsub releases buffer cleanly too.
local final_len = 0
for i = 1, 30 do
    local co = coroutine.create(function()
        return string.gsub("ab", "%w", function(c)
            coroutine.yield(c)
            return big80
        end)
    end)
    local ok1, y1 = coroutine.resume(co)
    assert(ok1 and y1 == "a")
    local ok2, y2 = coroutine.resume(co)
    assert(ok2 and y2 == "b")
    local ok3, res, cnt = coroutine.resume(co)
    assert(ok3 and cnt == 2 and #res == 160000)
    final_len = #res
end

print("edge_gsub_suspended_oom_ok", final_len)
