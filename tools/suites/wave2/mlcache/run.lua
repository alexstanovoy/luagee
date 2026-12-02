local survey = require("survey")
local host = require("mlcache_host")
local cache_library = require("resty.mlcache")
assert(require("string.buffer").encode)
local cache = assert(cache_library.new("my_mlcache", "cache_shm"))

survey.case("upstream t/02-get TEST 13 table from L3/L1/L2", function()
  local calls = 0
  local function cb()
    calls = calls + 1
    return {hello = "world", subt = {foo = "bar"}}
  end
  for _, level in ipairs({3, 1, 2}) do
    if level == 2 then cache.lru:delete("key") end
    local data, err, hit = cache:get("key", nil, cb)
    assert(not err, err)
    assert(hit == level and calls == 1)
    assert(type(data) == "table" and data.hello == "world" and data.subt.foo == "bar")
    print("CACHE\t" .. level .. "\t" .. data.hello .. "\t" .. data.subt.foo)
  end
  print("MAP_WIRE\t" .. survey.hex(host.records["my_mlcache\0key"][1]))
end)

survey.case("1000 L2 hits using exact binary string.buffer values", function()
  local function cb()
    local array = {}
    for i = 1, 32 do array[i] = {i, -i, i + 0.25, "hello\000world", i % 2 == 0} end
    return array
  end
  local data, err, level = cache:get("array", nil, cb)
  assert(not err and data[32][4] == "hello\000world" and level == 3, err)
  for i = 1, 1000 do
    cache.lru:delete("array")
    local expected = 1 + (i % 32)
    local value, next_err, next_level = cache:get("array")
    assert(not next_err and next_level == 2 and value[expected][1] == expected
      and value[expected][2] == -expected and value[expected][3] == expected + 0.25
      and value[expected][4] == "hello\000world" and value[expected][5] == (expected % 2 == 0), next_err)
  end
  print("ARRAY_WIRE\t" .. survey.hex(host.records["my_mlcache\0array"][1]))
end)

survey.case("L3 xpcall and L1 pcall suspend and resume within one cache lookup", function()
  local callbacks = 0
  local function loader(argument)
    assert(argument == "request")
    callbacks = callbacks + 1
    local token = coroutine.yield("load")
    return {token}
  end
  local function serializer(value)
    callbacks = callbacks + 1
    local suffix = coroutine.yield("serialize", value[1])
    return value[1] .. suffix
  end
  local co = coroutine.create(function()
    return cache:get("protected", {l1_serializer = serializer}, loader, "request")
  end)
  local ok, event = coroutine.resume(co)
  assert(ok and event == "load", event)
  local ok2, event2, token = coroutine.resume(co, "reply")
  assert(ok2 and event2 == "serialize" and token == "reply", event2)
  local ok3, value, err, hit = coroutine.resume(co, "!")
  assert(ok3 and value == "reply!" and err == nil and hit == 3, tostring(value))
  assert(callbacks == 2 and coroutine.status(co) == "dead" and next(host.locks) == nil)
  print("RESUME\tload\tserialize\treply!\t3")
end)

survey.case("release shared LRU after both cache owners die", function()
  local function shared_lru()
    local first = assert(cache_library.new("weak_lru", "cache_shm"))
    local second = assert(cache_library.new("weak_lru", "cache_shm"))
    assert(first.lru == second.lru, "same cache name and dictionary should share an LRU")
    return first.lru
  end
  local weak = setmetatable({shared_lru()}, {__mode = "v"})
  collectgarbage("collect")
  assert(weak[1] == nil, "mlcache retained the LRU after its owners died")
  local cache = assert(cache_library.new("weak_lru", "cache_shm"))
  local value, err, level = cache:get("key", nil, function() return "recreated" end)
  assert(value == "recreated" and level == 3, err)
end)
survey.finish()
