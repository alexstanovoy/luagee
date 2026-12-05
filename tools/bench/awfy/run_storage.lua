local bench = require("storage")
if not bench:inner_benchmark_loop(50) then error("storage failed verification") end
print("storage: ok (50)")
