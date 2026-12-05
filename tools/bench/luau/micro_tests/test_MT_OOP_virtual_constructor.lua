-- --bench-args: --fflags=DebugLuauUserDefinedClasses,DebugLuauUserDefinedClassesRuntime
local bench = require("bench_support") or require("../bench_support")

function test()

    local Number = {}
    Number.__index = Number

    function Number:new(class, v)
        local self = {
            value = v
        }
        setmetatable(self, Number)
        return self
    end

    function Number:Get()
        return self.value
    end

    for i=1,100000 do
        local n = Number:new(42)
    end

end

bench.runCode(test, "MT OOP: virtual constructor")