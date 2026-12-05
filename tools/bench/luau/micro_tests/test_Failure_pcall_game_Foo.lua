local bench = require("bench_support") or require("../bench_support")

function test()

    function test() return game.Foo end

    for i=0,10000 do pcall(test) end

end

bench.runCode(test, "Failure: pcall game.Foo")