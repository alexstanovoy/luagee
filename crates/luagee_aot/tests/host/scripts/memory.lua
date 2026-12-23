-- What a call leaves behind, what it keeps, and what is too much for any call.
local what, amount = ...
if what == "churn" then
  local t = {}
  for i = 1, amount do t[i % 100 + 1] = { i, tostring(i) } end
elseif what == "text" then
  return #("x"):rep(amount)
elseif what == "keep" then
  Kept = Kept or {}
  for i = 1, amount do Kept[#Kept + 1] = ("x"):rep(64) .. #Kept end
elseif what == "forget" then
  Kept = nil
elseif what == "bomb" then
  return pcall(function()
    local t, i = {}, 1
    while true do
      t[i] = { i, i + 1, i + 2, i + 3 }
      i = i + 1
    end
  end)
elseif what == "call" then
  return pcall(amount)
end
return true
