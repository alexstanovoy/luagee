-- What a test says of a value holds in what follows it, under any name, and no longer than that.
local function copy(value)
  local kind = type(value)
  local result
  if kind == "table" then
    result = {}
    for k, v in next, value, nil do result[copy(k)] = copy(v) end
    setmetatable(result, copy(getmetatable(value)))
  else
    result = value
  end
  return result
end
local original = setmetatable({1, {2, 3}, name = "x", [true] = false}, {__index = {inherited = 5}})
local other = copy(original)
other[2][1] = 20
print(original[2][1], other[2][1], other.name, other[true], other.inherited, getmetatable(other) ~= getmetatable(original))
local function describe(x)
  local kind = type(x)
  if kind == "number" then x = x + 1 return kind .. " " .. x end
  if kind == "string" then x = {x} return kind .. " " .. #x end
  if kind == "nil" then return "nothing" end
  if kind == "boolean" and x then return "yes" end
  return kind
end
print(describe(1), describe("a"), describe(nil), describe(true), describe(false), describe({}), describe(print))
local function defaulted(options)
  options = options or {}
  local width = options.width or 80
  local name = options.name and options.name:upper() or "NONE"
  local on = options.on == nil and true or options.on
  return width, name, on
end
print(defaulted()); print(defaulted({width = 5, name = "a", on = false})); print(defaulted({on = true}))
local x = 5
local kind = type(x)
x = "now a string"
if kind == "number" then print(x:upper()) end
local function first(...) local a = ... if a and a ~= 0 then return a end return "none" end
print(first(), first(nil), first(false), first(0), first(7), first("s"))
-- A call on text that may be missing fails when it is.
local function trimmed(text) return (text:gsub("%.d$", "")) end
print(trimmed("sub.d"), pcall(trimmed), pcall(trimmed, nil))
local function upper(text) return string.upper(text) end
print(upper("a"), pcall(upper, nil))
