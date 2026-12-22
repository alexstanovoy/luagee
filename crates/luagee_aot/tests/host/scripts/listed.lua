-- The host lists the keys of tables: those it is given, those inside them, and what the program's functions return.
local pair = { 3, 4, kind = "pair", open = true }
pair.kind = pair.kind .. "s"
pair.open = nil
pair.last = #pair
local nest = { inner = { deep = pair.kind, 5 }, 6 }
local late = { name = "late" }
for i = 2, 5 do late[i] = i * i end
Subscribe("shape", function(n) return { n, n / 2, extra = true } end)
return List(pair), List(nest), List({}), List(late), pair.kind, nest.inner.deep
