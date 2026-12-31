-- Finalizers run where the host is called, and what the host refuses is refused at the line that called it.
local model, count = ...
local function ask() Refuse("text") end
for i = 1, count do
  newproxy(model)
  local _, said = pcall(ask)
  if said ~= "refusing:3: refused: text" then return said end
end
return "refusing:3: refused: text"
