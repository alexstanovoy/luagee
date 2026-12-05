local bench = require("bench_support") or require("../bench_support")

function test()

    local abs = math.abs

    local sum = 0
    for i=-500000,500000 do sum = sum + abs(i) end
    print(math.floor(sum))

end

bench.runCode(test, "AbsSum: abs")