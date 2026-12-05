local bench = require("bench_support") or require("../bench_support")

function test()

    for i=1,300 do
        local t = {}
        for j=1,1000 do
            table.insert(t, j)
        end
    end

end

bench.runCode(test, "TableInsertion: table.insert")