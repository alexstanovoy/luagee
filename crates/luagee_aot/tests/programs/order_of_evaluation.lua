-- What a statement reads is read when its turn comes, whatever the rest of it changes: in assignments, calls and operators.
local function show(name, ...)
  local shown = { ... }
  for i = 1, select("#", ...) do shown[i] = type(shown[i]) == "table" and "table" or tostring(shown[i]) end
  print(name, table.concat(shown, " "))
end

-- A table and a key are taken before any variable of the same assignment is set.
local function shift(t, i)
  local first = t
  t[i], t, i = "second", {}, i + 2
  show("shift", first[1], first[2], first[3], #t, t[2], i)
  first[i], i = "at", 1
  show("shift", first[1], first[4], i)
end
shift({}, 2) shift({ 1, 2, 3 }, 2)
local function append(items)
  local list, n = {}, 1
  for _, item in ipairs(items) do list[n], n = item, n + 1 end
  list[n + 1], list[n], n = "end", "last", n + 2
  return table.concat(list, " ", 1, n - 1), n, list[n - 1]
end
show("append", append({ "a", "b" })) show("append", append({ "c" }))
local function rename(o, k) o[k], k = 1, "after" return o.before, o.after, k end
show("rename", rename({}, "before")) show("rename", rename({ after = 0 }, "before"))
local function follow(o) local first = o o.x, o = 1, { x = 2 } return first.x, o.x end
show("follow", follow({})) show("follow", follow({ x = 5 }))
local function link(list, node) list.next, list = node, list.next return list, node.next end
show("link", link({ next = "old" }, {}))
local function nested(t, i) t[i][i], t[i], i = "in", "over", i + 1 return t[1], t[2], i end
show("nested", nested({ {}, {} }, 1)) show("nested", nested({ {}, {} }, 2))
local function deep(t, i) local inner = t[i] t[i][i + 1], t[i], i = "in", i, i + 5 return inner[1], inner[2], inner[3], t[1], t[2], i end
show("deep", deep({ {}, {} }, 1)) show("deep", deep({ {}, {} }, 2))
local function swap(t, i, j) t[i], t[j], i, j = t[j], t[i], j, i return t[1], t[2], t[3], i, j end
show("swap", swap({ 1, 2, 3 }, 1, 3)) show("swap", swap({ 1, 2, 3 }, 2, 1))
local function rotate(a, b, c) a, b, c = b, c, a return a, b, c end
show("rotate", rotate(1, "2", nil)) show("rotate", rotate({} and 1, 2, 3))
local function twice(a) a, a = 1, 2 return a end
show("twice", twice(0))
local function thrice(a, t) a, t.x, a, t.x, a, t.x = 1, "one", 2, "two", "three" return a, t.x end
show("thrice", thrice(0, {})) show("thrice", thrice(nil, { x = 1 }))
local function known(a) a, a = "text", 2 return a .. "!", type(a) end
show("known", known())
local function fewer(a, b, t) a, b, t[a] = b return a, b, t[1], t[2] end
show("fewer", fewer(1, 2, { "x", "y" }))

-- The same for variables that other functions change.
local function captured(t, i)
  local function bump(by) i = i + by return i end
  local function other() t = {} return "other" end
  local first = t
  t[i + 1] = bump(2)
  show("captured", first[1], first[2], first[3], first[4], i)
  t[i] = bump(1)
  show("captured", first[1], first[2], first[3], first[4], first[5], i)
  t[i], i = bump(1), 1
  show("captured", first[1], first[2], first[3], first[4], first[5], first[6], i)
  t[i + 1], i = other(), 7
  show("captured", first[1], first[2], first[3], t[1], t[2], i)
  t[i], t[bump(1)], t[i] = bump(1), bump(1), i
  show("captured", t[7], t[8], t[9], t[10], i)
  show("captured", i, bump(1), i, i + bump(1), bump(1) + i, i .. bump(1) .. i, ({ i, bump(1), i })[1])
  return i
end
show("captured", captured({}, 1)) show("captured", captured({ "a", "b", "c" }, 2))
local up, list = 1, {}
local function change(by) up = up + by return up end
local function outside()
  list[up] = change(1)
  list[up + 1] = change(1)
  list[up], up = change(1), 1
  local before = list
  list[up], list = change(1), {}
  show("outside", before[1], before[2], before[3], before[4], up, #list)
  list = before
  return up, change(1), up, up + change(1), up < change(1), change(1) > up, up == change(0), -up + change(1)
end
show("outside", outside()) show("outside", outside())
glob, globs = 1, {}
local function globals()
  globs[glob], glob = "one", glob + 1
  globs[glob + 1], glob, globs = "three", glob + 1, globs
  return globs[1], globs[2], globs[3], glob
end
show("globals", globals()) show("globals", globals())

-- Operands, arguments, fields and results that change what others read.
local function mix(a)
  local function set(b) a = b return b end
  local t = { a, set(5), a, k = a, [set(6)] = a, a }
  local method = { m = function(_, ...) return ... end }
  show("mix", t[1], t[2], t[3], t[4], t.k, t[6])
  show("mix", a, set(7), a, method:m(a, set(8), a))
  show("mix", a + set(9), a * set(2) + a, a .. set(3), (a < set(4)), (a and set(1)) + a, (a == set(2) or a))
  show("mix", (function(...) return select("#", ...), ... end)(a, set(1), a))
  local x, y, z = a, set(3), a
  if a == set(4) or a == 4 then x = x + a end
  for i = a, set(6) do y = y + i end
  return x, y, z, a, set(0), a
end
show("mix", mix(1)) show("mix", mix(10))
