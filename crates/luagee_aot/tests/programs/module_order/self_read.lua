local prev = package.loaded.self_read
print("self_read_type", type(prev))
if prev then
  local ok, err = pcall(function() return prev.state end)
  print("self_read_index", ok, err:match("attempt to index[^\n]*"))
end
return { state = "ok" }
