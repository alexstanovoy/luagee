-- A method call itself names the method on error, while its return value used as a bad operand does not.
local Class = {}
Class.__index = Class
function Class.new(v) return setmetatable({ value = v }, Class) end
function Class:get() return self.value end
function Class:add(n) return n end

local o_tbl = Class.new({})
local o_num = Class.new(5)
local o_nil = Class.new(nil)

-- Direct method call errors still name the method.
local bad_method = setmetatable({ bad = 5 }, Class)
print("call_method", pcall(function() return bad_method:bad() end))
print("lib_method", pcall(function() return ("abc"):sub({}) end))

-- Bad operands produced by method calls must not say `method 'get'`.
print("arith_l", pcall(function() return o_tbl:get() + 1 end))
print("arith_r", pcall(function() return 1 + o_tbl:get() end))
print("unm", pcall(function() return -o_tbl:get() end))
print("len", pcall(function() return #o_num:get() end))
print("concat", pcall(function() return o_tbl:get() .. "x" end))
print("index", pcall(function() return o_num:get().x end))
print("newindex", pcall(function() o_num:get().x = 1 end))
print("call_res", pcall(function() return o_tbl:get()() end))
print("chain", pcall(function() return o_tbl:add(5):get() end))
print("and_res", pcall(function() return (true and o_tbl:get()) + 1 end))
print("or_res", pcall(function() return (false or o_tbl:get()) + 1 end))
print("iter_res", pcall(function() for x in o_tbl:get() do end end))
print("nil_arith", pcall(function() return o_nil:get() + 1 end))
