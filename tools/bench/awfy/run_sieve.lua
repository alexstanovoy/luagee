local bench = require("sieve")
if not bench:inner_benchmark_loop(250) then error("sieve failed verification") end
print("sieve: ok (250)")
