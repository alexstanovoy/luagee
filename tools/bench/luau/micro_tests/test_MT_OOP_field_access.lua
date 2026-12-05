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

    local n = Number.new(42)

    for i=1,10000000 do
        local _ = n.value
    end

end

bench.runCode(test, "MT OOP: field access")