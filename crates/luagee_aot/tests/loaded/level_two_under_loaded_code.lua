-- what code loaded later calls is known to no build, and the record of calls may lack some of them
local run = loadstring(("local f = ... local ok, m = pcall(f) return ok, m"):rep(#"a"), "@loaded.lua")
local function raise() error("E", 2) end
local function raise_deeper() raise() end
local function catch(f)
    local _, m = run(f)
    return m
end
local function catch_tostring()
    local _, m = pcall(tostring, setmetatable({}, { __tostring = raise }))
    return m
end
print(catch(raise))
print(catch(raise_deeper))
print(pcall(catch, raise))
print(pcall(run, raise))
print(pcall(raise))
print(catch_tostring())
print(pcall(catch_tostring))
print(run(catch_tostring))
