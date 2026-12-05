local bench = require("cd")
if not bench:inner_benchmark_loop(10) then error("cd failed verification") end
print("cd: ok (10)")
