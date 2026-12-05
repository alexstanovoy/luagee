local bench = require("bench_support") or require("../bench_support")

function test()
    local Number = {}
    Number.__index = Number

    function Number.new(v)
        local self = {
            value = v
        }
        setmetatable(self, Number)
        return self
    end

    function Number:Get()
        return self.value
    end

    for i=1,1000000 do
        local n = Number.new(42)
    end

end

bench.runCode(test, "MT OOP: constructor")