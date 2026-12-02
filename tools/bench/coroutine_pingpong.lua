local resume, yield = coroutine.resume, coroutine.yield
local function player(x)
    for _ = 1, 300000 do
        x = yield((x * 3 + 7) % 65521)
    end
    return x
end
local a, b = coroutine.create(player), coroutine.create(player)
local function exchange(co, x)
    local ok, value = resume(co, x)
    assert(ok, value)
    return value
end
local x, sum = 5, 0
for _ = 1, 300000 do
    x = exchange(a, x)
    x = exchange(b, x)
    sum = (sum + x) % 1000000007
end
exchange(a, x)
exchange(b, x)
assert(coroutine.status(a) == "dead" and coroutine.status(b) == "dead")
print(sum, x)
