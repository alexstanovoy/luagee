-- expect: ok
-- contract: in_contract
-- Zero-arg xpcall error parity (sync and coroutine) and assert number formatting parity.

local ok0, err0 = pcall(xpcall)
assert(ok0 == false)
assert(string.find(err0, "bad argument #1", 1, true), "sync pcall(xpcall): " .. tostring(err0))
assert(string.find(err0, "value expected", 1, true), "sync pcall(xpcall): " .. tostring(err0))

local ok1, err1 = pcall(function()
    return xpcall()
end)
assert(ok1 == false)
assert(string.find(err1, "bad argument #1", 1, true), "sync xpcall(): " .. tostring(err1))
assert(string.find(err1, "value expected", 1, true), "sync xpcall(): " .. tostring(err1))

local co1 = coroutine.create(xpcall)
local cok1, cerr1 = coroutine.resume(co1)
assert(cok1 == false)
assert(string.find(cerr1, "bad argument #1", 1, true), "co xpcall: " .. tostring(cerr1))
assert(string.find(cerr1, "value expected", 1, true), "co xpcall: " .. tostring(cerr1))

local co2 = coroutine.create(function()
    coroutine.yield("ready")
    return xpcall()
end)
local ry, rval = coroutine.resume(co2)
assert(ry == true and rval == "ready")
local cok2, cerr2 = coroutine.resume(co2)
assert(cok2 == false)
assert(string.find(cerr2, "bad argument #1", 1, true), "co2 xpcall(): " .. tostring(cerr2))
assert(string.find(cerr2, "value expected", 1, true), "co2 xpcall(): " .. tostring(cerr2))

-- assert(false, float) formats identically with identical fuel.
local aok, aerr = pcall(assert, false, 1.25)
assert(aok == false and string.find(aerr, "1.25", 1, true), tostring(aerr))

print("ok")
