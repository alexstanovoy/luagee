-- Closure-heavy functional pipeline: nested upvalue captures, stateful accumulators, and higher-order combinators.
local function compose(f, g)
    return function(x)
        return f(g(x))
    end
end

local function make_affine(scale, bias)
    local hits = 0
    return function(x)
        hits = hits + 1
        return (x * scale + bias + (hits % 13)) % 65521
    end
end

local function map_filter_fold(list, mapper, pred, folder, init)
    local acc = init
    for i = 1, #list do
        local v = mapper(list[i])
        if pred(v) then
            acc = folder(acc, v)
        end
    end
    return acc
end

local data = {}
for i = 1, 32 do
    data[i] = (i * 19 + 7) % 100
end

local total = 0
for round = 1, 8000 do
    local f1 = make_affine(3 + (round % 5), 11 + (round % 7))
    local f2 = make_affine(5 + (round % 3), 17 + (round % 11))
    local pipe = compose(f2, f1)
    local threshold = (round * 29) % 20000
    local pred = function(v)
        return (v % 3) ~= 0 and v >= threshold % 1000
    end
    local factor = 1 + (round % 9)
    local folder = function(acc, v)
        return (acc * 7 + v * factor) % 1000000007
    end
    local r = map_filter_fold(data, pipe, pred, folder, round)
    total = (total + r) % 1000000007
end

print(total)
