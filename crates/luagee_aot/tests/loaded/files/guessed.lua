-- The program runs one file once, and only the run knows which: the functions that sets are those the program calls.
local name = table.concat({ "t", "er" })
local meter = dofile("parts/me" .. name)
print(meter.read(4), meter.read(5), above(12), above(3))
limit = limit + 1
print(above(12), meter.limit())
