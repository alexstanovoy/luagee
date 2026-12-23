-- Every statement and operator in loaded code.
local function run(text, ...) return assert(loadstring(text .. " --" .. tostring(1)))(...) end

print(run([[
  local kept = {}
  for i = 1, 3 do kept[#kept + 1] = function() i = i + 1 return i end end
  local a, b = kept[1](), kept[1]()
  local s = 0
  for _, v in pairs({ 10, 20, x = 30 }) do s = s + v end
  local i = 0
  repeat local done = i >= 4 i = i + 1 until done
  while true do i = i + 1 if i > 10 then break end end
  for j = 10, 1, -3 do s = s + j end
  do local k = 1 ::top:: k = k + 1 if k < 5 then goto top end s = s + k end
  for q = 1, 3 do if q == 2 then goto continue end s = s + q ::continue:: end
  return a, b, kept[2](), s, i, select("#", ...), ...
]], nil, nil))
for _, loop in ipairs({ "3, 1", "1, 3", "1, 2, 0.5", "5, 1, -2", "'2', '4'" }) do
  print(run("local s = 0 for i = " .. loop .. " do s = s + i end return s"))
end
print(run("local a, b, c = (function() return 1, 2, 3 end)(), 10 return a, b, c"))
print(run("local t = {} t.x, t.y = 1, 2, 3 local i = 1 i, t[i] = i + 1, 20 return t.x, t.y, i, t[1]"))
print(run("local x = 1 do local x = 2 x = x + 1 end local function f() return x end x = 5 return x, f()"))
print(run("if ... then return 'yes' elseif 1 then return 'else' end", false), run("return ... and 1 or 2", nil))
print(run("local x repeat local y = (x or 0) + 1 x = y until y > 3 return x"))

print(run("return 1 and 2, nil and 1, false or 'x', nil or false, 1 == 1 and 'y' or 'n', not nil, not 1"))
print(run("return 2 ^ 3 ^ 2, -2 ^ 2, 7 % -3, -7 % 3, 1 / 0, -1 / 0, '10' + 5, '3' * '4', 10 .. 20"))
print(run("return 1 < 2, 1 <= 1, 'a' < 'b', 'a' >= 'b', 1 ~= 2, '1' == 1, 2 > 1, #'abc', -'2'"))
print(run("return 0x10, 1e3, .5, 3., 'a\\65\\n', [[long]], [==[]]]==]"))
print(run("local t = { 1, 2, a = 1, [2] = 5, 3, [4] = 4, [10] = 10, f = { g = { 'deep' } } } return #t, t[2], t[10], t.f.g[1]"))
print(run("local t = { n = 1 } function t.inc(by) t.n = t.n + by end function t:get() return self.n end t.inc(4) return t:get()"))
print(run("return ('x'):rep(3, ','), ('%d'):format(3.0), #{ n = 1, 1, nil, 3 }"))
print(run("return (...)", 1, 2), run("return ..., 3", 1, 2))

-- Long ones: nothing in them nests, so nothing overflows.
print(run("return 0" .. ("+1"):rep(20000)))
print(#run("return " .. ("'a'.."):rep(150) .. "'b'"))
local ring = {}
ring.a = ring
print(run("local a = ... return a" .. (".a"):rep(50), ring) == ring)
local list = {}
for i = 1, 120 do list[i] = "v" .. i end
print(#run("return { '" .. table.concat(list, "', '") .. "' }"))
local loop = "local function f(n, sum) if n == 0 then return sum end return f(n - 1, sum + 1) end return f(...)"
print(run(loop, 200000, 0))
