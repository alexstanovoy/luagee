-- Work of every kind that costs fuel.
local rounds = ...
local texts, seen = {}, {}
for i = 1, rounds do
  texts[i] = ("item %d"):format(i * 7 % 13)
  seen[texts[i]] = (seen[texts[i]] or 0) + 1
end
table.sort(texts)
local keys = 0
for _ in pairs(seen) do keys = keys + 1 end
return keys, #table.concat(texts), select(2, table.concat(texts, ";"):gsub("%d+", "#"))
