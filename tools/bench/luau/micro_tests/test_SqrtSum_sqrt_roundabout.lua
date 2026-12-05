local bench = require("bench_support") or require("../bench_support")

function test()

    local sqrt = nil or math.sqrt -- breaks fastcall analysis

    local sum = 0
    for i=0,500000 do sum = sum + sqrt(i) end
    print(math.floor(sum * 1000 + 0.5))

end

bench.runCode(test, "SqrtSum: sqrt roundabout")