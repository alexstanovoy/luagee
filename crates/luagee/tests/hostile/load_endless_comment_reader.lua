-- expect: limit module_size
-- Keep the source a comment while reaching the source cap before the fuel cap.
local first = true
return load(function()
  if first then first = false return "--" end
  return "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"
end)
