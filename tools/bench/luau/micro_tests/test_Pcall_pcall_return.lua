local bench = require("bench_support") or require("../bench_support")

function test()

    function test() return 1 end

    for i=0,100000 do pcall(test) end

end

bench.runCode(test, "Pcall: pcall return")