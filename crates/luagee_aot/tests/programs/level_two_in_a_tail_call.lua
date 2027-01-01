-- `error` in tail position takes the place of its caller, so level 2 is past the protected call
local function check_number(value, name)
    if type(value) ~= "number" then
        return error(name .. " must be a number", 2)
    end
    return value
end
local function guarded(value)
    local ok, m = pcall(check_number, value, "speed")
    return ok, m
end
print(guarded(1))
print(guarded("fast"))
