STALE_RUNS = (STALE_RUNS or 0) + 1
local M, state = { n = STALE_RUNS }, {}
function M.push(x)
    state[#state + 1] = x
    return #state
end
return M
