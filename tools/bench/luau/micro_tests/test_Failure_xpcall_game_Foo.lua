local bench = require("bench_support") or require("../bench_support")

function test()

    function test() return game.Foo end
    function err(e) return e end

    for i=0,10000 do xpcall(test, err) end

end

bench.runCode(test, "Failure: xpcall game.Foo")