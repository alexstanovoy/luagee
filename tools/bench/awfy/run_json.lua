local bench = require("json")
if not bench:inner_benchmark_loop(5) then error("json failed verification") end
print("json: ok (5)")
