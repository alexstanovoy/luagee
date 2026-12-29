XP_DIRECT_RUNS = (XP_DIRECT_RUNS or 0) + 1
local M, state = { n = XP_DIRECT_RUNS }, {}
function M.push(x)
    state[#state + 1] = x
    return #state
end
return M
