local host = require("mlcache_host")
local cache = assert(require("resty.mlcache").new("wire_compat", "cache_shm"))
local cases = require("wire_cases")
local assert_same = require("survey").asserter().same
local expected_map = {hello = "world", subt = {foo = "bar"}}
local expected_array = {}
for i = 1, 32 do
  expected_array[i] = {i, -i, i + 0.25, "hello\000world", i % 2 == 0}
end

local function check_l2(key, bytes, expected)
  assert(type(bytes) == "string")
  host.records[cache.ns_prefix .. key] = {bytes, nil, math.huge}
  local value, err, level = cache:get(key)
  assert(not err and level == 2, err)
  assert_same(expected, value)
end

assert(#cases == 2, "expected luagee and LuaJIT producers")
for i, producer in ipairs(cases) do
  check_l2("map-" .. i, producer.map, expected_map)
  check_l2("array-" .. i, producer.array, expected_array)
end
print("MLCACHE-CROSS-DECODE-OK 4")
