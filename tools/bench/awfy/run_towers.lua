local bench = require("towers")
if not bench:inner_benchmark_loop(25) then error("towers failed verification") end
print("towers: ok (25)")
