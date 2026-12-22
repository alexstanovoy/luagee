-- How long a table is, and what it holds, after a constructor with nils, calls and `...` at its end.
local function f(...) return ... end
local function show(name, t)
  local keys = {}
  for k, v in pairs(t) do keys[#keys + 1] = tostring(k) .. "=" .. tostring(v) end
  print(name, #t, table.concat(keys, " "))
end
show("lit", {1, nil, 3})
show("lit4", {1, nil, 3, nil})
show("call", {f(1, nil, 3)})
show("calltail", {f(1, nil, 3, nil)})
show("mix", {1, f(nil, 3)})
show("mix2", {nil, f(nil, 3)})
show("mix3", {nil, nil, f(3)})
show("nils", {f(nil, nil, nil)})
show("lead", {nil, 2})
show("key", {[1] = 9, f(7, nil, 8)})
local function v(...) show("va", {...}); show("va2", {0, ...}); show("va3", {..., 5}) end
v(1, nil, 3) v(nil, 2) v() v(nil) v(nil, nil, 5)
local t = {f(1, nil, 3)}
t[4] = 4 show("then4", t)
t[2] = 2 show("then2", t)
t[#t + 1] = "e" show("append", t)
local u = {1, nil, 3}
u[#u + 1] = "e" show("append2", u)
