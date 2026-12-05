local bench = require("queens")
if not bench:inner_benchmark_loop(50) then error("queens failed verification") end
print("queens: ok (50)")
