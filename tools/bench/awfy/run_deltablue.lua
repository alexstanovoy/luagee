local bench = require("deltablue")
if not bench:inner_benchmark_loop(500) then error("deltablue failed verification") end
print("deltablue: ok (500)")
