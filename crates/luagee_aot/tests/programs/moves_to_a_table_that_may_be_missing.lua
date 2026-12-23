-- `table.move` without a target, or with one that is nil, moves within its table and returns that.
local function pick(flag)
    local t1, t2 = { 10, 20, 30, 40 }, { 100, 200, 300, 400 }
    local target = flag and t2 or nil
    local moved = table.move(t1, 1, 2, 3, target)
    print(flag, moved == t1, moved == t2, moved[3], moved[4], t1[3], t2[3])
end
pick(false) pick(true)
local function optional(source, target) return table.move(source, 1, #source, 1, target) end
local numbers, names = { 1, 2 }, { "a", "b" }
print(optional(numbers) == numbers, optional(names, {})[1], optional(names)[2], optional({ 7, 8 }, nil)[1])
print(table.move({ n = "own field", 1 }, 1, 1, 2).n, table.move({ 1 }, 1, 1, 1, { n = "other" }).n)
local ok, message = pcall(table.move, { 1 }, 1, 1, 1, #numbers == 2 and 5 or nil)
print(ok, message)
local function texts(t, into) local r = table.move(t, 1, 1, 5, into) return type(r[5]), r[5] end
print(texts({ "text" })) print(texts({ 5 }, {})) print(texts({ true }, nil))
