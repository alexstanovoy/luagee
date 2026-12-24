-- The table a coroutine has its globals in goes with the coroutine: when it has ended, and when nobody can resume it.
local setfenv = loadstring("return " .. "setfenv")()
local ended, dropped, circular = setmetatable({}, { __mode = "v" }), setmetatable({}, { __mode = "v" }), setmetatable({}, { __mode = "v" })

local function count(t)
  local n = 0
  for _ in pairs(t) do n = n + 1 end
  return n
end

local function begin(environment)
  local co = coroutine.create(function(environment)
    setfenv(0, environment)
    return coroutine.yield(), loadstring("return " .. "name")()
  end)
  assert(coroutine.resume(co, environment))
  return co
end

local function fill(kept)
  for i = 1, 50 do
    local environment = { name = "of " .. i }
    local co = begin(environment)
    ended[i] = environment
    kept[#kept + 1] = select(3, assert(coroutine.resume(co)))
    assert(coroutine.status(co) == "dead")

    environment = { name = i }
    begin(environment)
    dropped[i] = environment

    environment = { name = i }
    environment.co = begin(environment)
    circular[i] = environment
  end
end

local kept = {}
fill(kept)
collectgarbage()
collectgarbage()
print(#kept, kept[1], kept[50])
print(count(ended), count(dropped), count(circular))

-- One that is only suspended keeps it, hands it on to those it makes, and a new one in an old place has none of it.
local alive = coroutine.wrap(function()
  setfenv(0, { name = "alive", tostring = tostring })
  local made = coroutine.wrap(function() while true do coroutine.yield(loadstring("return " .. "name")()) end end)
  coroutine.yield()
  while true do coroutine.yield(loadstring("return " .. "name")(), made()) end
end)
alive()
collectgarbage()
print(alive())
name = "of all"
print(coroutine.wrap(function() return loadstring("return " .. "name")() end)())
print(alive())
