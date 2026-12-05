local bench = require("nbody")
if not bench:inner_benchmark_loop(250000) then error("nbody failed verification") end
print("nbody: ok (250000)")
