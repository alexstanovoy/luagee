-- Calls its function once, and leaves it to the host.
local function step(n)
  return n + 1
end

return step, step(1)
