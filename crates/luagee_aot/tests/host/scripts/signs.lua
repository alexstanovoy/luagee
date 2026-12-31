-- Shows what says itself how it is shown. The other function is only ever given numbers here.
local sign = setmetatable({}, { __tostring = function() return "a sign" end })

function Twice(n)
  return n * 2
end

function Show()
  print(sign)
  return Twice(21)
end
