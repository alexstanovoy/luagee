local bench = require("bench_support") or require("../bench_support")

function test()

    for i=-500000,500000 do assert(i) end

end

bench.runCode(test, "Assert")