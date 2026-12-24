-- Every name and every label is found, however many there are. (A source is paid for by its length: what looked through
-- all of them for each took seconds for these.)
local concat, load_source = table.concat, loadstring

-- Labels: each `goto` skips the statement after it.
local parts = { "local n = 0 " }
for i = 1, 20000 do parts[#parts + 1] = "goto l" .. i .. " n = n + 1 ::l" .. i .. ":: " end
parts[#parts + 1] = "n = n + 1 do goto l20001 end n = 100 ::l20001:: ::l20002:: return n"
print(load_source(concat(parts))())

-- Variables: those of forty functions around, some with a name that others have, too.
local before, after = {}, {}
for depth = 1, 40 do
  local names, values = {}, {}
  for i = 1, 150 do names[i], values[i] = "v" .. depth .. "_" .. i, depth * 1000 + i end
  names[151], values[151] = "same", depth
  before[depth] = "local " .. concat(names, ",") .. " = " .. concat(values, ",") .. " return function() "
  after[depth] = "end "
end
local f = assert(load_source(concat(before)
  .. "local a = 0 " .. ("a = a + v1_1 + v40_150 + same nobody = a "):rep(2000)
  .. "do local same = 'inner' a = a .. same end return a .. same, v20_7, v1_1 " .. concat(after)))
for _ = 1, 40 do f = f() end
print(f())
print(nobody)
