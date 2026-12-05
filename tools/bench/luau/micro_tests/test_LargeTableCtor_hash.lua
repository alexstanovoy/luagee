local bench = require("bench_support") or require("../bench_support")

function test()

  for i=1,100000 do
    local t = { a = 1, b = 2, c = 3, d = 4, e = 5, f = 6 }
  end

end

bench.runCode(test, "LargeTableCtor: hash")