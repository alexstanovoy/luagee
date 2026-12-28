SINGLE_RUNS = (SINGLE_RUNS or 0) + 1
local M, state = { n = SINGLE_RUNS }, {}
function M.push(x)
    state[#state + 1] = x
    return #state
end
return M
