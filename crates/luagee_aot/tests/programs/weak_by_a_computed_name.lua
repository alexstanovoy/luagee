-- A table is weak whatever way its metatable got a `__mode`: what is gone is gone when the program looks.
local mode = table.concat({ "__", "mode" })
local keys, values = setmetatable({}, { [mode] = "k" }), setmetatable({}, { [mode] = "v" })
do
    local key, value = {}, {}
    keys[key], values.field, values[1] = 1, value, value
    print(next(keys) == key, values.field == value, values[1] == value)
end
collectgarbage()
print(next(keys), values.field, values[1])
local kept = {}
keys[kept], values.kept = "kept", kept
collectgarbage()
print(keys[kept], values.kept == kept)
kept = nil
collectgarbage()
print(next(keys), next(values))
