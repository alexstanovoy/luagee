-- Modules and files whose names the program puts together: all that begin alike are compiled in.
for _, name in ipairs({"a", "b", "a"}) do print(require("sub." .. name).name) end
print((require("sub.c")))
local base = (...) or "sub.x"
local where = ("sub.x"):gsub("%.x$", "")
print(require(where .. ".a") == require("sub.a"))
print(pcall(require, "sub." .. "zzz"))
for _, name in ipairs({"a", "b"}) do print((pcall(require, "sub." .. name))) end
for _, name in ipairs({"a", "b"}) do dofile("sub/" .. name) end
print(("%d-%s"):format(5, "x"), ("ab"):rep(3, ","), ("Hello"):lower():upper(), string.sub("hello", 2, -2))
print(pcall(function() return dofile("sub/d") end))
for _, name in ipairs({"a", "zzz"}) do print((pcall(function() return dofile("sub/" .. name) end))) print(loadfile("sub/" .. name) ~= nil, select(2, loadfile("sub/" .. name))) end
print(pcall(function() local which = "z" .. tostring(1) local _ = dofile("sub/" .. which) end))
