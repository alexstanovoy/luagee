-- How a function asks who called it: `pcall(error, text, level)`.
local function where(level) local _, text = pcall(error, "", level) return text end
local function at(level) local _, text = pcall(error, "@", 2 + level) return text end
local function outer() return where(2), where(3), at(0), at(1) end
print(outer())
print(select(2, pcall(error, "a longer message than sixteen bytes", 2)))
