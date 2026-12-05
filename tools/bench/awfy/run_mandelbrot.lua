local bench = require("mandelbrot")
if not bench:inner_benchmark_loop(500) then error("mandelbrot failed verification") end
print("mandelbrot: ok (500)")
