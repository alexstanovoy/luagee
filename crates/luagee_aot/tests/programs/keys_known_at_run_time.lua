-- Keys that are only known when the program runs, on tables whose fields have fixed places, and numbers as keys.
local function pick(i) return ({"alpha", "beta", "gamma", "delta"})[i] end
local t = {alpha = 1, beta = 2}
for i = 1, 4 do t[pick(i) .. ""] = i * 10 end
print(t.alpha, t.beta, t.gamma, t.delta, t.omega)
local u = {alpha = 1}
u[(#t == 0) and "beta" or "gamma"] = 5
print(u.alpha, u.beta, u.gamma)
for _, k in ipairs({"alpha", "beta", "gamma"}) do io = io; print(k, u[k]) end
local s = setmetatable({}, {__index = {run = "R", wait = "W"}})
for i = 1, 3 do local k = i == 1 and "run" or i == 2 and "wait" or "none"; print(s[k], rawget(s, k)); s[k] = i end
print(s.run, s.wait, s.none)
local m = {a = 1}
local key = (function() return "b" end)()
m[key] = 2; m["a"] = nil
print(m.a, m.b, m[key], m["a"])
local c = {x = 1, y = 2, z = 3, longer_field_name_that_is_not_short_at_all_really = 4}
for _, k in ipairs({"x", "longer_field_name_that_is_not_short_at_all_really", "q"}) do print(k, c[k]) end
c[string.rep("x", 1)] = 9 print(c.x)
c[string.rep("k", 60)] = 7 print(c[string.rep("k", 60)], c.kk)
local n = {[0.5] = 1, [2^52] = 2, [3] = 3}
local s = 0
for k, v in pairs(n) do s = s + k * v; print(k, v) end
print(s)
for k in pairs({[1e300] = true}) do print(k) end
local u = {}
u[-1.5] = "x"; u[1] = "y"
for k, v in next, u do print(k, v) end
print(2^51 + 1, 2^53 % 7, (2^52 + 1) % 1000)
for i = 2^52, 2^52 + 2 do print(i) end
local big = 2^51 - 2
for i = 1, 5 do big = big + 1 end
print(big, big == 2^51 + 3)

-- A table that gets a field under a name known only then, where another kind of table has the same field for certain.
local function computed(k, v) local t = {alpha = 1, beta = 2} t[k .. ""] = v return t end
local function plain(v) return {alpha = 3, beta = 4, gamma = v} end
local function wide(v) return {alpha = 5, a1 = 1, a2 = 2, a3 = 3, a4 = 4, a5 = 5, a6 = 6, omega = v} end
for _, k in ipairs({"alpha", "gamma", "delta", "omega", "a6"}) do
  for i = 1, 2 do
    local t = i == 1 and computed(k, "computed") or plain(k)
    print(k, i, t.alpha, t.beta, t.gamma, t.delta, rawget(t, "gamma"), t[k])
  end
  for i = 1, 2 do
    local t = i == 1 and computed(k, "computed") or wide(k)
    print(k, i, t.alpha, t.beta, t.a6, t.omega, rawget(t, "omega"), t[k])
  end
end

-- Long names the compiler can work out, though the program makes them: in tables that are iterated, and in others.
local function long(n) return string.rep("k", n) end
for _, listed in ipairs({ true, false }) do
  local t = { x = 1 }
  t[string.rep("k", 60)] = 7
  if listed then for k, v in pairs(t) do print(#k, v) end end
  print(t[string.rep("k", 60)], rawget(t, ("k"):rep(60)), t[long(60)], t[long(59) .. "k"])
  t.kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk = 8
  print(t[string.rep("k", 60)], t[long(60)], t.kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk)
  t[long(60)] = nil
  print(t[string.rep("k", 60)], next(t))
end
local names = {}
for i = 38, 40 do names[string.rep("n", i)] = i end
print(names[string.rep("n", 38)], names[string.rep("n", 39)], names[string.rep("n", 40)], names[string.rep("n", 41)])
local inherits = setmetatable({}, { __index = names })
print(inherits[string.rep("n", 38)], inherits[string.rep("n", 39)], inherits["n" .. string.rep("n", 39)])
for k, v in pairs(names) do assert(#k == v) end
