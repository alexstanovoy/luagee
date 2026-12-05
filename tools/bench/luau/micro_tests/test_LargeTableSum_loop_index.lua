local bench = require("bench_support") or require("../bench_support")

function test()

    local t = {}

    for i=1,1000000 do t[i] = i end

    local sum = 0
    for i=1,#t do sum = sum + t[i] end
    print(math.floor(sum))

end

bench.runCode(test, "LargeTableSum: for i=1,#t")