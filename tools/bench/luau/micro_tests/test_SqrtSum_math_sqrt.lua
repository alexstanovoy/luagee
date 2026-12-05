local bench = require("bench_support") or require("../bench_support")

function test()

    local sum = 0
    for i=0,500000 do sum = sum + math.sqrt(i) end
    print(math.floor(sum * 1000 + 0.5))

end

bench.runCode(test, "SqrtSum: math.sqrt")