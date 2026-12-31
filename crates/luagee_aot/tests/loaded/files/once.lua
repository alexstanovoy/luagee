-- The program runs this file once, and loaded code whenever it likes: each run has variables of its own.
local counter = dofile("parts/counter")
print(counter.add(1), counter.add(2), counter.log())
local more = assert(loadstring("return dofile(...)" .. (" "):rep(#tostring(1))))
local other = more("parts/counter")
print(other.add(10), other.add(20), other.log(), counter.add(3), counter.log())
print(more("parts/counter").add(5), counter.add(4), counter.log(), other.log())
