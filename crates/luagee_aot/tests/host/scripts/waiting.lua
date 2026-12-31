-- Objects that have a finalizer of loaded code die while the host is given texts that nobody else holds.
local model, count = ...
local right = 0
for i = 1, count do
  newproxy(model)
  local text = Shout("text number " .. i)
  if text == "TEXT NUMBER " .. i then right = right + 1 end
end
return right
