-- A program that knows of no host, and runs a file once: from as deep as whoever runs it lets it call.
local function load() return dofile("counter") end
local ok, made = pcall(load)
return ok, ok and made.add(1), ok and made.add(2)
