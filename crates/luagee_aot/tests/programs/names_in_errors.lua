-- How errors name what they are about: tables behind `__newindex`, and the functions of loops.
local steps = 4
local M = setmetatable({}, { __newindex = 5, __index = 6 })
local N = setmetatable({}, { __newindex = M, __index = M })
local field = { m = M, n = N }
local tests = {
  function() M[steps % 3] = nil end, function() M[steps % 3] = 1 end, function() M.x = nil end, function() M.x = 1 end, function() M["x" .. steps] = 2 end, function() M[1] = 2 end,
  function() return M[steps % 3] end, function() return M.x end, function() return M["x" .. steps] end, function() return M[1] end, function() return M.x.y end, function() return M:x() end,
  function() N[steps % 3] = 1 end, function() N.x = 1 end, function() N["x" .. steps] = 2 end, function() return N[steps % 3] end, function() return N.x end, function() return N["x" .. steps] end,
  function() field.m[steps % 3] = 1 end, function() field.m.x = 1 end, function() return field.m[steps % 3] end, function() return field.m.x end, function() field.n.x = 1 end, function() return field.n.x end,
  function() local l = M l[steps % 3] = 1 end, function() local l = M l.x = 1 end, function() local l = M return l[steps % 3] end, function() local l = M return l.x end,
}
for i, q in ipairs(tests) do print(i, pcall(q)) end
do
  local steps = 4
  local M = setmetatable({}, { __newindex = 5 })
  local N = setmetatable({}, { __newindex = M })
  local tests = {
    function() function M.x() end end, function() M.x = function() end end, function() M.x, steps = 1, 4 end, function() for _ = 1, 1 do M.x = 1 end end,
    function() M.x = steps end, function() M.x = steps + 1 end, function() M[steps] = 1 end, function() M[steps] = steps end, function() M[steps % 3] = steps % 3 end, function() M["a" .. steps] = {} end,
    function() M.x = {} end, function() M.x = M end, function() M.x = N.y end, function() M.x = true end, function() M[true] = 1 end, function() M[N] = 1 end, function() N.x = function() end end, function() function N.f() end end,
    function() function N:f() end end, function() M.x = "text" end, function() M[1.5] = 1 end, function() M.x = nil end, function() M.x = false end, function() M.x = -steps end, function() M.x = tostring(1) end, function() M.x = select(1, 2) end,
  }
  for i, q in ipairs(tests) do print(i, pcall(q)) end
end

print(pcall(function() for k in next, 5 do end end))
local step = next
print(pcall(function() for k in step, 5 do end end))
print(pcall(function() local s = next for k in s, 5 do end end))
local function two() return next, 5 end
print(pcall(function() for k in two() do end end))
local t = { n = next }
print(pcall(function() for k in t.n, 5 do end end))
print(pcall(next, 5))
print(pcall(function() for k in string.gmatch, 5 do end end))
print(pcall(function() for k in string.byte, {} do end end))
print(pcall(function() for k in 5 do end end))
print(pcall(function() for k in nil do end end))
print(pcall(function() for k in t.x do end end))
print(pcall(function() for k in t do end end))
print(pcall(function() local f = ipairs({}) for i, v in f, 5, 0 do end end))
print(pcall(function() for i, v in ipairs({}) do end for i in select(1, ipairs({})), 7, 0 do end end))

-- What a handler of a userdata led to has the userdata's name.
local proxy = newproxy(true)
local meta = getmetatable(proxy)
local like = setmetatable({}, meta)
shared = proxy
local name = "x"
for _, handler in ipairs({ "text", 5, setmetatable({}, { __index = true, __newindex = true }) }) do
  meta.__index, meta.__newindex = handler, handler
  for _, o in ipairs({ proxy, like }) do
    print(pcall(function() return o.x end))
    print(pcall(function() return o[name] end))
    print(pcall(function() return o.x.y end))
    print(pcall(function() return o:x() end))
    print(pcall(function() o.x = 1 end))
    print(pcall(function() o.x = #name end))
    print(pcall(function() o[name] = 1 end))
    print(pcall(function() o[1] = #name end))
    print(pcall(function() local p = { q = o } p.q.x = 1 end))
    print(pcall(function() local p = { q = o } return p.q.x end))
  end
  print(pcall(function() shared.x = name end))
  print(pcall(function() return shared.x end))
end
