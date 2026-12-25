-- A function ending in a tail call to `coroutine.yield` stays in the coroutine's traceback while suspended.
local function clean(text)
  return (text:gsub("\n%s*%[C%][^\n]*", ""))
end

local function direct(n)
  if n == 0 then return n end
  return coroutine.yield(n)
end

local co = coroutine.create(direct)
print("direct_res", coroutine.resume(co, 2))
print("direct_tb", clean(debug.traceback(co)))
print("direct_end", coroutine.resume(co, 9))

-- Nested helper whose own tail call yields.
local function nested_body(n)
  local v = direct(n)
  return v + 1
end
local co2 = coroutine.create(nested_body)
print("nested_res", coroutine.resume(co2, 3))
print("nested_tb", clean(debug.traceback(co2)))
print("nested_end", coroutine.resume(co2, 10))

-- Local alias for `coroutine.yield`.
local pause = coroutine.yield
local function aliased(n)
  if n == 0 then return n end
  return pause(n)
end
local co3 = coroutine.create(aliased)
print("alias_res", coroutine.resume(co3, 4))
print("alias_tb", clean(debug.traceback(co3)))
print("alias_end", coroutine.resume(co3, 11))

-- Dynamic tail callee: plain function, `coroutine.yield`, and multi-step `__call` chains.
local function id(n) return n end
local function dynamic_tail(n, f)
  if n == 0 then return n end
  return f(n)
end
local w1 = setmetatable({}, { __call = coroutine.yield })
local w2 = setmetatable({}, { __call = w1 })
local w3 = setmetatable({}, { __call = w2 })
for i, f in ipairs({ id, coroutine.yield, w1, w3 }) do
  local c = coroutine.create(dynamic_tail)
  local res = { coroutine.resume(c, 5, f) }
  print("dyn", i, #res, res[1], type(res[2]), res[#res])
  print("dyn_tb", i, clean(debug.traceback(c)))
  if coroutine.status(c) == "suspended" then
    print("dyn_end", i, coroutine.resume(c, 12))
  end
end

-- Tail call to a Lua function that itself tail-calls `coroutine.yield`.
local function relay(n)
  return direct(n)
end
local co4 = coroutine.create(relay)
print("relay_res", coroutine.resume(co4, 6))
print("relay_tb", clean(debug.traceback(co4)))
print("relay_end", coroutine.resume(co4, 13))

-- Method tail call yielding.
local obj = { wait = coroutine.yield }
local function via_method(n)
  if n == 0 then return n end
  return obj:wait(n)
end
local co5 = coroutine.create(via_method)
print("method_res", select("#", coroutine.resume(co5, 7)))
print("method_tb", clean(debug.traceback(co5)))
print("method_end", coroutine.resume(co5, 14))

-- A tail call of a non-callable value keeps the calling function in the traceback.
local function bad_tail(z)
  return z()
end
local ok1, tb1 = xpcall(function() return bad_tail(nil) end, debug.traceback)
print("bad_nil", ok1, clean(tb1))
local ok2, tb2 = xpcall(function() return bad_tail({}) end, debug.traceback)
print("bad_tbl", ok2, clean(tb2))
local loop = {}
setmetatable(loop, { __call = loop })
local ok3, tb3 = xpcall(function() return bad_tail(loop) end, debug.traceback)
print("bad_loop", ok3, clean(tb3))
