local t, i = {}, 1
t[i], i = "first", 2
print(i, t[1], t[2])

local original = t
t[i], original[i + 1], t, i = "second", "third", {}, 4
print(i, original[2], original[3], original[4], next(t))

local key, left, right = "before", {}, {}
left[key], right[key], key = "L", "R", "after"
print(key, left.before, right.before, left.after, right.after)
