-- `tostring` in code that may be suspended: a string is itself there, too, and no error in a `__tostring` gets a place
-- that is not its own.
local show = ({ tostring, print })[1]
getmetatable("").__tostring = function(s) return "asked for " .. s end

local function shown(value)
  coroutine.yield("before")
  local text = show(value)
  coroutine.yield(text)
  return select("#", pcall(show, value)), pcall(show, value)
end

local slow = setmetatable({}, { __tostring = function() return coroutine.yield("within"), "more" end })
local odd = setmetatable({}, { __tostring = function() error("odd", 2) end })
local own = setmetatable({}, { __tostring = function() error("its own") end })
local nameless = setmetatable({}, { __tostring = function() error({}) end })
for i, value in ipairs({ "a string", "", ("long "):rep(20), 1.5, slow, odd, own, nameless }) do
  local co = coroutine.create(shown)
  repeat
    local results = { coroutine.resume(co, value) }
    for k, result in ipairs(results) do results[k] = type(result) == "table" and "a table" or tostring(result) end
    print(i, unpack(results))
  until coroutine.status(co) == "dead"
end
getmetatable("").__tostring = nil
