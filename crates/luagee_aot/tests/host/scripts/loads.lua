-- A file the host runs with globals of its own, run by the program with the program's.
dofile("hooks")
OnTick(5)
return ticks, History(), rawget(_G, "ticks")
