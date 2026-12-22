-- Tables go both ways.
return function(list)
  local sum = 0
  for _, n in ipairs(list) do sum = sum + n end
  list.sum = sum
  list[#list + 1] = list.last
  return { list = list, mean = sum / list.count, [1] = "one" }
end
