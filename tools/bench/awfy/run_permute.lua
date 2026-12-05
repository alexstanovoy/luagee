local bench = require("permute")
if not bench:inner_benchmark_loop(50) then error("permute failed verification") end
print("permute: ok (50)")
