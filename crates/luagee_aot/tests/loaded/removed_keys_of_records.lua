-- The same as in `removed_keys` for records, whose fields have places of their own: only code that nobody knew gives them
-- other keys, lists them and makes them weak.
local function collect() collectgarbage() collectgarbage() end
local modes = { "none", "k", "v", "kv" }
local weaken = loadstring("local t, mode = ... if mode ~= 'none' then setmetatable(t, { __mode = mode }) end --" .. tostring(1))
local put = loadstring("local t, k, v = ... t[k] = v --" .. tostring(1))
local listed = loadstring([[
  local t, all = ..., {}
  for k, v in pairs(t) do all[#all + 1] = (type(k) == "string" and k or type(k)) .. "=" .. tostring(v) end
  return table.concat(all, " ") --]] .. tostring(1))
local function record() return { b = 1, a = 2, c = 3, d = 4, e = 5, f = 6, g = 7, h = 8, i = 9 } end
local function come_and_go(t, count, seen)
  local objects = {}
  for i = 1, count do
    objects[i] = {}
    seen(objects[i], i)
    put(t, objects[i], i)
  end
  for i = 1, count do put(t, objects[i], nil) end
end

-- An object that gets the address of one that a record forgot does not get its place.
local objects = {}
for _, mode in ipairs(modes) do
  local record_at, records, others = {}, {}, 0
  for i = 1, 12 do
    records[i] = record()
    weaken(records[i], mode)
    come_and_go(records[i], 4, function(object) record_at[("%p"):format(object)] = i end)
    put(records[i], records, "first")
  end
  collect()
  for _ = 1, 200 do
    local object = {}
    objects[#objects + 1] = object
    local at = record_at[("%p"):format(object)]
    if at and records[at] then
      put(records[at], object, "second")
      if not listed(records[at]):match("table=first table=second$") then others = others + 1 end
      records[at] = false
    end
  end
  print("same address", mode, others)
end

-- Objects that are removed, kept by nothing or by something else, the record itself among them.
for _, mode in ipairs(modes) do
  local t, watched, kept = record(), setmetatable({}, { __mode = "v" }), {}
  weaken(t, mode)
  local function watch(object, i) watched[i] = object end
  put(t, t, "itself")
  come_and_go(t, 3, watch)
  kept[1] = function() end
  put(t, kept[1], "one")
  put(t, t, nil)
  collect()
  for i = 2, 3 do
    kept[i] = {}
    put(t, kept[i], i)
  end
  put(t, t, "itself again")
  t.a = nil
  collect()
  t.a = "again"
  print("record", mode, next(watched), listed(t))
  come_and_go(t, 40, watch)
  collect()
  t.j = 10
  print("record", mode, next(watched), listed(t))
end
