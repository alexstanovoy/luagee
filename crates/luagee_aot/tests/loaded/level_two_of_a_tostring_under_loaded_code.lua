local run = loadstring(("local o = ... local _, m = pcall(tostring, o) return m"):rep(#"a"), "@loaded.lua")
local object = setmetatable({}, { __tostring = function() error("E", 2) end })
local function catch()
    local m = run(object)
    return m
end
print(catch())
print(pcall(run, object))
print(pcall(tostring, object))
