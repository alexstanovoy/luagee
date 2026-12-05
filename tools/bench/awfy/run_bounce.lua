local bench = require("bounce")
if not bench:inner_benchmark_loop(50) then error("bounce failed verification") end
print("bounce: ok (50)")
