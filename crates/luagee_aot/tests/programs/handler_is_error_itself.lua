local LONG = ("a message longer than sixteen bytes "):rep(4)
local function vm_error() local t = nil local x = t.y return x end
local function lib_error() local s = string.rep() return s end
local function raised() error("R", 0) end
local function handler_error() local x = setmetatable({}, { __index = raised }).x return x end
local function call_error() local f = nil f() end
local function callback_error() table.sort({ 1, 2 }, raised) end
local function tail_error() return raised() end
local FAILS = { vm_error, lib_error, raised, handler_error, call_error, callback_error, tail_error }
for i, f in ipairs(FAILS) do print(i, xpcall(f, error)) end
print(xpcall(function() error(LONG, 0) end, error))
