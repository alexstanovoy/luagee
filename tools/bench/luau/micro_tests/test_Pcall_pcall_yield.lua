local bench = require("bench_support") or require("../bench_support")

function test()

    function test() coroutine.yield() return 1 end

    for i=0,100000 do
        local co = coroutine.create(function() return pcall(test) end)
        coroutine.resume(co)
        coroutine.resume(co)
    end

end

bench.runCode(test, "Pcall: pcall yield")