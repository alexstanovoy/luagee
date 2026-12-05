-- Deterministic bench_support shim: runs each benchmark once without ambient os.clock()
-- and prints a stable marker line so external harnesses verify exact output.
local bench = {}

function bench.runCode(f, description)
    f()
    print("bench: " .. tostring(description))
end

return bench
