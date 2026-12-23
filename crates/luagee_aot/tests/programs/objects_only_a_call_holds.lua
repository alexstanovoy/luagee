-- Objects no variable holds: a receiver while its method is looked for, what an iterator goes on from, and operands while
-- the others are computed.

local trash = {}
local function collect()
    collectgarbage()
    for i = 1, 50 do trash[i] = { text = "junk", n = -1 } end
    collectgarbage()
end
local methods = { name = function(self, more) return self.text .. (more or "") end }
local found = { __index = function(_, key) collect() return methods[key] end }
local function make(i) return setmetatable({ text = "object " .. i, n = i }, found) end
for i = 1, 4 do
    print(make(i):name(), make(i):name(" and more"), (make(i):name(tostring(i):rep(3))))
end
local proxy = newproxy(true)
getmetatable(proxy).__index = function(p, key) collect() return function(self) return self == p, key end end
print(proxy:method())

-- What an iterator gave last goes back to it, whatever the loop did to its variable.
local function nodes(n)
    local list
    for i = n, 1, -1 do list = { text = "node " .. i, next = list } end
    return function(state, node) if node then return node.next end return table.remove(state) end, { list }
end
for turn = 1, 3 do
    local seen = {}
    for node in nodes(4) do
        seen[#seen + 1] = node.text
        node = turn == 1 and nil or turn == 2 and {} or node
        collect()
    end
    print(table.concat(seen, ", "))
end

local texts = {}
for node in nodes(30) do
    texts[#texts + 1] = { node.text .. "," }
    node = nil
end
local joined = ""
for i = 1, #texts do joined = joined .. texts[i][1] end
print(joined)

local sums = { __add = function(a, b) collect() return setmetatable({ n = a.n + b.n }, getmetatable(a)) end }
sums.__eq = function(a, b) collect() return a.n == b.n end
sums.__lt = function(a, b) collect() return a.n < b.n end
sums.__le = function(a, b) collect() return a.n <= b.n end
sums.__concat = function(a, b) collect() return (type(a) == "table" and a.n or a) .. (type(b) == "table" and b.n or b) end
sums.__unm = function(a) collect() return setmetatable({ n = -a.n }, getmetatable(a)) end
sums.__call = function(self, other) collect() return self.n * other.n end
local function number(n) return setmetatable({ n = n }, sums) end
for i = 1, 3 do
    print(((number(i) + number(10)) + (number(20) + number(i))).n, (number(i) + number(1)) == (number(1) + number(i)))
    print((number(i) + number(1)) < (number(2) + number(i)), (number(i) + number(1)) <= (number(0) + number(i)))
    print((number(i) + number(1)) .. (number(2) + number(i)) .. "!", (-number(i)).n, number(i)(number(i) + number(1)))
    local t = { number(i) + number(1), key = number(i) + number(2), [(number(i) + number(3)).n] = number(i) + number(4) }
    print(t[1].n, t.key.n, t[i + 3].n)
    local a, b, c = number(i) + number(1), number(i) + number(2), (number(i) + number(3)).n
    print(a.n, b.n, c, (number(i) + number(5) or trash).n)
end
local function three(i) return number(i) + number(1), number(i) + number(2), number(i) + number(3) end
local function count(...) collect() local n = 0 for i = 1, select("#", ...) do n = n + (select(i, ...)).n end return n end
print(count(three(1)), count(number(1) + number(1), three(2)), (select(2, three(3))).n)
print(#trash)
