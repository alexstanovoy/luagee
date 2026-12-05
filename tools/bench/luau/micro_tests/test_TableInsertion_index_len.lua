local bench = require("bench_support") or require("../bench_support")

function test()

    for i=1,300 do
        local t = {}
        for j=1,1000 do
            t[#t+1] = j
        end
    end

end

bench.runCode(test, "TableInsertion: t[#t+1]")