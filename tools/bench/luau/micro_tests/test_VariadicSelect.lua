local bench = require("bench_support") or require("../bench_support")

function test()

	function sum(...)
		local res = 0
		local length = select("#", ...)
		for i = 1, length do
			local item = select(i, ...)
			res = res + item
		end
		return res
	end

	local total = 0
	for i=1, 100000 do
		total = total + sum(1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
	end
	print(math.floor(total))

end

bench.runCode(test, "VariadicSelect")
