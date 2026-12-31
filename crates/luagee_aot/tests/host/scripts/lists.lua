-- Goes through a list, and asks for a global at every item that nobody sets.
local list = {}
for i = 1, 64 do list[i] = i end

function RaiseAll()
  for i = 1, #list do
    if Mode == nil then list[i] = list[i] + 1 end
  end
  return #list
end
