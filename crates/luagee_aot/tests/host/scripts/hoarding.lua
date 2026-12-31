-- Takes more memory than there is, and leaves an object whose finalizer calls the host.
local object = newproxy(true)
getmetatable(object).__gc = function() Make() end
local hoard = {}
for i = 1, 1000 do hoard[i] = ("x"):rep(100000) .. i end
return object, hoard
