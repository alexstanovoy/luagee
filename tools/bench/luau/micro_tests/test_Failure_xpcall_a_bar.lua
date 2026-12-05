local bench = require("bench_support") or require("../bench_support")

function test()

    function test(a) return a.bar end
    function err(e) return e end

    for i=0,10000 do xpcall(test, err) end

end

bench.runCode(test, "Failure: xpcall a.bar")