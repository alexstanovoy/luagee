-- Single worker with a fixed clock, no IPC and uncontended locks.
local host = { records = {}, locks = {}, clock = 1501831735.25 }

local dict = {}
function dict:set(key, value, ttl, flags)
  host.records[key] = {value, flags, ttl > 0 and host.clock + ttl or math.huge}
  return true
end
function dict:get_stale(key)
  local row = host.records[key]
  if row then return row[1], row[2], row[3] <= host.clock end
end

package.preload["resty.lrucache"] = function()
  local methods = {}
  function methods:get(key)
    local row = self.entries[key]
    if row and row[2] > host.clock then return row[1] end
  end
  function methods:set(key, value, ttl)
    self.entries[key] = {value, ttl and host.clock + ttl or math.huge}
  end
  function methods:delete(key) self.entries[key] = nil end
  return {new = function()
    return setmetatable({entries = {}}, {__index = methods})
  end}
end

package.preload["resty.lock"] = function()
  local methods = {}
  function methods:lock(key)
    assert(not host.locks[key], "concurrent lock excluded from this fixture")
    host.locks[key], self.key = true, key
    return 0
  end
  function methods:unlock()
    assert(host.locks[self.key], "missing lock")
    host.locks[self.key] = nil
    return true
  end
  return {new = function(_, shm)
    assert(shm == "cache_shm", "unexpected lock dictionary")
    return setmetatable({}, {__index = methods})
  end}
end

ngx = {
  now = function() return host.clock end,
  shared = {cache_shm = dict},
  thread = {},
  WARN = 1,
  ERR = 2,
  log = function(_, message) error(message) end,
}
return host
