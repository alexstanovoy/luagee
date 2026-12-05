local bench = require("bench_support") or require("../bench_support")

function test()

	local tab = {}

	for i=1, 1000000 do
		local j = i + 1
		tab[i] = function() return i,j end
	end
	local a, b = tab[1000000]()
	print(a, b)

end

bench.runCode(test, "UpvalueCapture")