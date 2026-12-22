-- Strings of up to five bytes live inside their value; those next to that length do not. Slices, joins, changes of case
-- and formats give the same text on both sides of the border.
local texts = { "", "a", "Bc", "d\0F", "gHi\255", "JkLmN", "oPqRsT", "\0\0\0\0\0", "Zz\0\0Zz", "0123456789012345678901234567890123456789" }

local function shown(text)
  return (text:gsub("[^%w]", function(c) return "<" .. c:byte() .. ">" end))
end

for _, a in ipairs(texts) do
  local line = { #a, shown(a:upper()), shown(a:lower()), shown(a:reverse()) }
  for i = -7, 7 do
    line[#line + 1] = shown(a:sub(i)) .. "," .. shown(a:sub(i, i)) .. "," .. shown(a:sub(1, i)) .. "," .. shown(a:sub(i, i + 4))
  end
  print(table.concat(line, " "))
end

local seen = {}
for _, a in ipairs(texts) do
  for _, b in ipairs(texts) do
    local joined, line = a .. b, {}
    seen[joined] = (seen[joined] or 0) + 1
    for _, c in ipairs(texts) do
      local all = a .. b .. c
      line[#line + 1] = #all .. (all == joined .. c and "=" or "!") .. (all < c and "<" or all > c and ">" or "=")
    end
    print(shown(joined), seen[joined], table.concat(line, " "))
  end
end
print("x" .. 1, 2 .. "y", 1 .. "", "" .. -0.5, 10 .. 20, "n" .. 1e15, "" .. "")

-- One byte.
for _, code in ipairs({ 0, 65, 127, 128, 255, 65.9, "66", 256, -1, 1e10, 0 / 0, "x", {}, false }) do
  local fine, text = pcall(string.char, code)
  print(fine, fine and text:byte() or text)
end
local function char(code) return string.char(code) end
print(pcall(char, 256), pcall(char, nil), pcall(char, "7"))
for code = 60, 70 do io = (io or "") .. string.char(code) end
print(io, string.char(), string.char(72, 105))

-- Formats that only join.
local function count(n) local c = 0 for _ = 1, n do c = c + 1 end return c end
for i = -2, 2 do
  print(string.format("%d", i), string.format("%s", i), string.format("<%d>", i * 1000), string.format("%s=%d;", "k" .. i, i))
end
print(string.format("%d", count(3)), string.format("%d%%", 5), string.format("%d%d", 1, 2), string.format("%s", "only"), string.format("none"), string.format(""))
print(string.format("%d", 2 ^ 53), string.format("%d", -2 ^ 53), string.format("%d", 1e14), string.format("%d", 99999999999999), string.format("%d", 123456789012345))
print(string.format("%d", 3.99), string.format("%d", -3.99), string.format("%d", -0), string.format("%s", -0), string.format("%d", "12"), string.format("%s", 1e100))
print(string.format("%s %s %s", nil, true, 0 / 0 ~= 0 / 0), string.format("%s", 1 / 0), string.format("%s", 0.1), string.format("%5d|%-5d|%05d", 1, 2, 3))
print(string.format("%s", setmetatable({}, { __tostring = function() return "shown" end })), string.format("%s", "a\0b") == "a\0b", string.format("%d", 7, 8))
for _, template in ipairs({ "%d", "%s", "%d %d", "%", "a%", "%y", "%d%" }) do
  print(template, pcall(string.format, template, "x"))
  print(template, pcall(string.format, template))
  print(template, pcall(string.format, template, 1))
end
print(pcall(function() return string.format("%d") end))
print(pcall(function() return string.format("%s and %d", 1) end))
print(pcall(function() return string.format("%d", {}) end))

-- Numbers in joined texts: how long they get is not known before, and equal texts are one key.
local numbers = { 0, -1, 7, 1234567890, -2 ^ 53, 2 ^ 63, 1e100, -1.7976931348623157e308, 0.1, 1 / 3, -1e-7, 1 / 0, -1 / 0, 0 / 0 }
local places = {}
for i, a in ipairs(numbers) do
  local b = numbers[#numbers - i + 1]
  local pair, three, long = a .. "," .. b, a .. "," .. b .. ":" .. a, ("-"):rep(30) .. a .. b .. a .. ("+"):rep(i)
  places[pair], places[three], places[long] = i, -i, i + 0.5
  print(pair, #three, #long, places[tostring(a) .. "," .. tostring(b)], places[table.concat { a, ",", b, ":", a }])
end
print(places["7,1e-07"], places["0,nan"] or places["0,-nan"], #(1 .. ""), 2 .. 3)
