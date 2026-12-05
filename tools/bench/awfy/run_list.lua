local bench = require("list")
if not bench:inner_benchmark_loop(100) then error("list failed verification") end
print("list: ok (100)")
