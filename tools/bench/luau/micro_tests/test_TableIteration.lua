local bench = require("bench_support") or require("../bench_support")

function test()

    local t = {}

    for i=1,100 do t[tostring(i)] = i end

    local sum = 0
    for i=1,10000 do
    for k,v in pairs(t) do sum = sum + v end
    end
    print(math.floor(sum))

end

bench.runCode(test, "TableIteration")