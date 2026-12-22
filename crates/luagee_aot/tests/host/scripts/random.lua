local drawn = {}
for i = 1, 6 do drawn[i] = math.random(1, 1000) end
return table.concat(drawn, " ")
