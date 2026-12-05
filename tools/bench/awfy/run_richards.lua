local bench = require("richards")
if not bench:inner_benchmark_loop(1) then error("richards failed verification") end
print("richards: ok (1)")
