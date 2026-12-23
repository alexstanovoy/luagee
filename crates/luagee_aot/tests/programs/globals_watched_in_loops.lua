-- `__newindex` and `__index` of the globals run at each access in a loop, and may change what the loop reads.
local t = { v = 1 }
setmetatable(_G, {
    __newindex = function(_, _, v) t.v = t.v + v end,
    __index = function(_, k) t.v = t.v + 1 return k end,
})
local sum = 0
for _ = 1, 5 do
    sum = sum + t.v
    G = 1
end
print(sum, t.v)

local text = 0
for _ = 1, 4 do
    text = text + t.v
    local _ = Missing
    text = text + t.v
end
print(text, t.v)

local kept = { n = 2, list = { 1, 2, 3 } }
setmetatable(_G, { __newindex = function() kept.n = kept.n * 2 kept.list = { kept.n } end })
local total, i = 0, 0
while i < 4 do
    total = total + kept.n + #kept.list + kept.list[1]
    H, i = "value", i + 1
end
print(total, kept.n)
repeat
    total = total + kept.n
    local before = kept.n
    A, B = 1, 2
until kept.n > 300 or before == kept.n
print(total, kept.n, rawget(_G, "A"), rawget(_G, "B"))
