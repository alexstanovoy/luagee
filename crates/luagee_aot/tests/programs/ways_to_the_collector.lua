-- Whatever way a collection is asked for, what is still in use stays.
local function churn() local garbage = {} for i = 1, 5 do garbage[i] = { i, { i } } end return #garbage end
local function check(name, way, ...)
  local t, s = { name }, "a string of its own, not a short one: " .. name
  local function f() return t[1] end
  way(...)
  churn()
  print(name, t[1], s, f())
end
local collect = collectgarbage
check("called", function() collect() end)
check("handed over", collect)
check("with a word", collect, "step")
local function inline(name)
  local t, u = { name }, { name }
  pcall(collectgarbage) churn() print(t[1])
  pcall(pcall, collectgarbage) churn() print(t[1])
  pcall(pcall, pcall, collectgarbage, "collect") churn() print(t[1])
  xpcall(collectgarbage, print) churn() print(t[1])
  xpcall(error, collectgarbage) churn() print(t[1])
  local v = { name }
  print(select(2, pcall(pcall, collectgarbage)), churn(), v[1])
  setmetatable({}, { __index = function() collectgarbage() end }).x = nil churn() print(t[1])
  local _ = setmetatable({}, { __index = collectgarbage }) print(pcall(function() return _.collect end)) churn() print(t[1], v[1])
  _ = setmetatable({}, { __call = collectgarbage }) print(pcall(_)) churn() print(t[1], v[1])
  local unary = setmetatable({}, { __unm = function() collectgarbage() return 1 end }) print(-unary) churn() print(t[1], v[1])
  print((string.gsub("collect", "%a+", collectgarbage))) churn() print(t[1], v[1])
  print(pcall(table.foreach, { "count" }, function(_, word) return type(collectgarbage(word)) end)) churn() print(t[1], v[1])
  print(pcall(table.sort, { 3, 2, 1 }, function(a, b) collectgarbage() return a < b end)) churn() print(t[1], v[1])
  for _ in coroutine.wrap(function() coroutine.yield(1) collectgarbage() end) do churn() end print(t[1], v[1])
  local co = coroutine.create(function() collectgarbage() local w = { name } coroutine.yield() collectgarbage() churn() return w[1] end)
  print(pcall(coroutine.resume, co)) churn() print(t[1], v[1])
  print(pcall(pcall, coroutine.resume, co)) churn() print(t[1], v[1])
  print(pcall(coroutine.wrap(collectgarbage))) churn() print(t[1], v[1])
  print(coroutine.resume(coroutine.create(collectgarbage), "collect")) churn() print(t[1], v[1])
  print(tostring(setmetatable({}, { __tostring = function() collectgarbage() return "shown" end }))) churn() print(t[1], v[1])
  print(loadstring("collectgarbage() return 5")()) churn() print(t[1], v[1])
  local way = ({ collectgarbage, churn })[#name % 2 + 1]
  way() churn() print(t[1], u[1], v[1])
  return function() return u[1] end
end
print(inline("one")()) print(inline("four")())
local ways = { collectgarbage, churn, function() return pcall(pcall, collectgarbage) end, coroutine.wrap(function() while true do coroutine.yield(collectgarbage()) end end) }
for i = 1, #ways do check("way " .. i, ways[i]) check("way " .. i, pcall, ways[i]) check("way " .. i, pcall, pcall, ways[i]) end

-- Each way alone in a function: nothing else there says that something may be collected.
local alone = {
  function(n) local t = { n } collectgarbage() local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } pcall(collectgarbage) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } pcall(pcall, collectgarbage) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } pcall(pcall, pcall, collectgarbage) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } xpcall(collectgarbage, type) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } xpcall(error, collectgarbage) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } pcall(xpcall, pcall, type, collectgarbage) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } local _ = setmetatable({}, { __index = collectgarbage }) pcall(rawequal, _, pcall(select, 2, _)) _ = pcall(function() return _.count end) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } local _ = setmetatable({}, { __call = function(_, f) f() end }) _(collectgarbage) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } local _ = setmetatable({}, { __call = collectgarbage }) pcall(_) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } string.gsub("count", "%a+", collectgarbage) string.gsub("collect", "%a+", collectgarbage) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } table.foreach({ collect = 1 }, function(word) collectgarbage(word) end) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } table.sort({ 2, 1 }, function(a, b) collectgarbage() return a < b end) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } coroutine.resume(coroutine.create(collectgarbage)) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } pcall(coroutine.resume, coroutine.create(collectgarbage)) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } pcall(pcall, coroutine.resume, coroutine.create(collectgarbage)) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } coroutine.wrap(collectgarbage)() local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } pcall(coroutine.wrap(collectgarbage)) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } pcall(pcall, coroutine.wrap(collectgarbage)) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } for _ in coroutine.wrap(collectgarbage) do break end local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } tostring(setmetatable({}, { __tostring = function() collectgarbage() return "" end })) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } loadstring("collectgarbage()")() local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } assert(loadstring("return pcall(pcall, collectgarbage)"))() local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } local way = n > 0 and collectgarbage or type way() local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } local way = n > 0 and collectgarbage or type pcall(pcall, way) local new = { 99 } return t[1], new[1] end,
  function(n) local t = { n } return pcall(pcall, collectgarbage) and ({ 99 })[1], t[1] end,
  function(n) return ({ n })[1], ({ { n }, pcall(pcall, collectgarbage), { 99 } })[1][1], (function(t, _, new) return t[1], new[1] end)({ n }, pcall(pcall, collectgarbage), { 99 }) end,
}
for i, way in ipairs(alone) do print(i, pcall(way, 7)) print(i, pcall(way, 8)) end
