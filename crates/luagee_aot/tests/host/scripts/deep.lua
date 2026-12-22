-- Calls nest as deep as the host's limits let them.
local function depth(n)
  if n == 0 then return 0 end
  return 1 + depth(n - 1)
end

local fine, result = pcall(depth, ...)
return fine, fine and result or result:match("stack overflow")
