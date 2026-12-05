local bench = require("bench_support") or require("../bench_support")

function test()

    local function pack(...)
        return {n = select('#', ...), ...}
    end

    for i=1,100000 do
        local t = pack(1,2,3,4,5,6,7,8,9,10)
    end

end

bench.runCode(test, "TableMarshal: {n=select,...}")