FLAKY_RUNS = (FLAKY_RUNS or 0) + 1
local t = { run = FLAKY_RUNS }
FLAKY_LOG[#FLAKY_LOG + 1] = t
if FLAKY_RUNS == 1 then
    error("flaky first load")
end
return t
