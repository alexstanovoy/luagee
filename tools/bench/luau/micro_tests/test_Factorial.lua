local bench = require("bench_support") or require("../bench_support")

function test()

    function fact (n)
        if n == 0 then
            return 1
        else
            return n * fact(n-1)
        end
    end

    local last = 0
    for loops=1,500 do
        for i=1,100 do
            last = fact(i)
        end
    end

end

bench.runCode(test, "Factorial")