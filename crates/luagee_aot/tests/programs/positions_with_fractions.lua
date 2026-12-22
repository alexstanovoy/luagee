-- Positions and counts with a fraction, known when compiled or not: each library function has its own way with them.
local function text(v)
  if type(v) ~= "table" then return tostring(v) end
  local items = {}
  for i = -3, 8 do if v[i] ~= nil then items[#items + 1] = i .. "=" .. tostring(v[i]) end end
  return "{" .. table.concat(items, " ") .. "}"
end
local function show(...)
  local parts = {}
  for i = 1, select("#", ...) do parts[i] = text((select(i, ...))) end
  print(table.concat(parts, "\t"))
end
local function changed(change, ...)
  local t = { 1, 2, 3 }
  return t, change(t, ...)
end
for _, x in ipairs({ -0.5, -1.5, 0.5, 1.5, 2.9999, -2.9999, "-0.5", "1.5" }) do
  show("move from", x, table.move({ 1, 2, 3 }, x, 3, 0))
  show("move until", x, table.move({ 1, 2, 3 }, 1, x, 2))
  show("move to", x, table.move({ 1, 2, 3 }, 1, 3, x))
  show("move all", x, table.move({ 1, 2, 3 }, x, x + 3, x + 1), table.move({ 1, 2, 3 }, x, x + 3, x + 1, {}))
  show("sub", x, ("hello"):sub(x), ("hello"):sub(1, x), ("hello"):byte(x, 5))
  show("rep", x, pcall(string.rep, "ab", x))
  show("concat", x, pcall(table.concat, { "a", "b", "c" }, ",", x, 3))
  show("insert", x, pcall(changed, table.insert, x, "n"))
  show("remove", x, pcall(changed, table.remove, x))
  show("unpack", x, pcall(unpack, { 1, 2, 3 }, x, 3))
  show("select", x, pcall(select, x, "a", "b", "c"))
  show("char", x, pcall(string.char, x))
  show("find", x, pcall(string.find, "hello", "l", x))
  show("bits", x, bit.tobit(x), bit.lshift(1, x), bit.band(x, 255))
  show("format", x, pcall(string.format, "%d %x %c", x, x, 65))
end
show("move", table.move({ 1, 2, 3 }, -0.5, 3, 0), table.move({ 1, 2, 3 }, -1.5, 3, 0), table.move({ 1, 2, 3 }, 1, 2.5, 2))
show("move", table.move({ 1, 2, 3 }, 1, 3, 1.5), table.move({ 1, 2, 3 }, 1, 3, -0.5), table.move({ 1, 2, 3 }, 0.9999999999999999, 3, 2))
show("sub", ("hello"):sub(-0.5), ("hello"):sub(-1.5), ("hello"):sub(1.5), ("hello"):sub(1, -1.5), ("hello"):byte(-1.5), ("hello"):byte(1.5, 2.9))
show("rep", ("ab"):rep(1.9), ("ab"):rep(-0.5), ("ab"):rep(0.99))
show("concat", table.concat({ "a", "b", "c" }, ",", 1.5, 2.9), table.concat({ "a", "b", "c" }, ",", -0.5 + 1.5))
show("insert", changed(table.insert, 1.5, "n"))
show("remove", changed(table.remove, 2.5))
show("unpack", unpack({ 1, 2, 3 }, 1.5, 2.5))
show("unpack", unpack({ 1, 2, 3 }, -0.5, 1))
show("select", select(1.5, "a", "b"))
show("select", select(-1.5, "a", "b"))
show("char", string.char(65.9), string.char(-0.5))
show("find", ("hello"):find("l", 3.9), ("hello"):find("l", -1.5))
show("format", ("%d %x"):format(2.5, 255.9), ("%d"):format(-2.5), ("%5.1f"):format(-0.05))
