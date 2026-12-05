local bench = require("havlak")
if not bench:inner_benchmark_loop(1) then error("havlak failed verification") end
print("havlak: ok (1)")
