-- Functions that the program itself always gives as many values. Others may give them fewer, or more.
local function count(...) return select("#", ...) end
local function sum(...)
  local all = 0
  for i = 1, select("#", ...) do all = all + (select(i, ...)) end
  return all
end
local function listed(...)
  local text = ""
  for i, value in ipairs({ ... }) do text = text .. i .. value end
  return text
end
local function bound(...)
  local one, _, three = ...
  return (one or "none") .. " " .. (three or "none")
end
local function tagged(...) return "tag", ... end
local function passed(...) return count(...), (bound(...)) end
local function empty(...) return select("#", ...), ... end
count(1, 2)
sum(1, 2)
listed(1, 2)
bound(1, 2)
tagged(1, 2)
passed(1, 2)
empty()
return {
  count = count, sum = sum, listed = listed, bound = bound,
  tagged = tagged, passed = passed, empty = empty,
}
