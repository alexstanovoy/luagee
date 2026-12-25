-- Weak-table liveness for parameters, running closures, and tail calls.
local w = setmetatable({}, { __mode = "v" })

-- 1. Parameter held only by a weak table stays alive until the function ends or reassigns it.
local function param_gc(x)
  w[1] = x
  collectgarbage()
  return w[1] ~= nil
end
print("param_gc", param_gc({}))
collectgarbage()
print("param_gc_after", w[1] ~= nil)

local function param_loop(x)
  w[1] = x
  local n = 0
  for i = 1, 200 do
    n = n + #(("a"):rep(8000) .. i)
  end
  return w[1] ~= nil, n > 0
end
print("param_loop", param_loop({}))
collectgarbage()
print("param_loop_after", w[1] ~= nil)

local function param_reassigned(x)
  w[1] = x
  collectgarbage()
  local before = w[1] ~= nil
  x = 5
  collectgarbage()
  return before, w[1] ~= nil, x
end
print("param_reassigned", param_reassigned({}))

-- Unused parameter holding a userdata with a finalizer delays finalization until return.
local finalized = 0
local function make_proxy()
  local p = newproxy(true)
  getmetatable(p).__gc = function() finalized = finalized + 1 end
  return p
end
local function hold_unused(p)
  collectgarbage()
  return finalized
end
print("unused_param", hold_unused(make_proxy()))
collectgarbage()
print("unused_param_after", finalized)

-- 2. Executing closure held only by a weak table stays alive while running, then collects.
w[2] = function()
  collectgarbage()
  return w[2] ~= nil
end
print("self_gc", w[2]())
collectgarbage()
print("self_gc_after", w[2] ~= nil)

w[3] = function()
  local n = 0
  for i = 1, 200 do
    n = n + #(("a"):rep(8000) .. i)
  end
  return w[3] ~= nil, n > 0
end
print("self_loop", w[3]())
collectgarbage()
print("self_loop_after", w[3] ~= nil)

local function make_self()
  local f = function()
    collectgarbage()
    return w[4] ~= nil
  end
  w[4] = f
  return f
end
print("self_factory", make_self()())
collectgarbage()
print("self_factory_after", w[4] ~= nil)

-- Direct tail call to a closure held only by a weak table: caller drops its local, callee keeps itself.
local function run_direct_tail()
  local f = function()
    collectgarbage()
    return w[5] ~= nil
  end
  w[5] = f
  return f()
end
print("self_direct_tail", run_direct_tail())
collectgarbage()
print("self_direct_tail_after", w[5] ~= nil)

-- 3. Non-self tail calls release caller's locals, parameters, varargs, and closure before callee runs.
local function check()
  collectgarbage()
  return w[1] ~= nil
end

local function tail_local()
  local x = {}
  w[1] = x
  return check()
end
print("tail_local", tail_local())

local function nontail_local()
  local x = {}
  w[1] = x
  return (check())
end
print("nontail_local", nontail_local())

local function tail_param(x)
  w[1] = x
  return check()
end
print("tail_param", tail_param({}))

local function tail_passes_child()
  local x = { sub = {} }
  w[1] = x
  w[6] = x.sub
  local function check_child(y)
    collectgarbage()
    return w[1] ~= nil, w[6] ~= nil
  end
  return check_child(x.sub)
end
print("tail_child", tail_passes_child())

-- Executing closure that tail-calls another function is released before the callee runs.
w[1] = function()
  return check()
end
print("tail_self_released", w[1]())

w[1] = function()
  return (check())
end
print("nontail_self_kept", w[1]())

-- Self tail call releases locals from the prior round.
local function self_tail(n)
  if n == 0 then
    collectgarbage()
    return w[1] ~= nil
  end
  local x = {}
  w[1] = x
  return self_tail(n - 1)
end
print("self_tail", self_tail(2))

-- Dynamic tail call, `__call` chain, and resumable builtins release caller locals.
local function tail_dynamic(fn)
  local x = {}
  w[1] = x
  return fn()
end
local callable = setmetatable({}, { __call = check })
print("tail_dyn_lua", tail_dynamic(check))
print("tail_dyn_call", tail_dynamic(callable))

local function tail_pcall()
  local x = {}
  w[1] = x
  return pcall(check)
end
print("tail_pcall", tail_pcall())

local function tail_gsub()
  local x = {}
  w[1] = x
  return string.gsub("a", "a", function()
    collectgarbage()
    return w[1] ~= nil and "alive" or "dead"
  end)
end
print("tail_gsub", tail_gsub())

local function tail_sort()
  local x = {}
  w[1] = x
  local seen
  local list = { 2, 1 }
  return table.sort(list, function(a, b)
    collectgarbage()
    seen = w[1] ~= nil
    return a < b
  end), seen
end
-- Non-tail (2 return values) vs true tail sort:
local sort_seen
local function tail_sort_true()
  local x = {}
  w[1] = x
  return table.sort({ 2, 1 }, function(a, b)
    collectgarbage()
    sort_seen = w[1] ~= nil
    return a < b
  end)
end
tail_sort_true()
print("tail_sort", sort_seen)

-- Tail call to non-resumable natives (`coroutine.yield`) keeps caller locals alive.
local co = coroutine.create(function()
  local x = {}
  w[1] = x
  return coroutine.yield()
end)
coroutine.resume(co)
collectgarbage()
print("tail_yield_kept", w[1] ~= nil)
coroutine.resume(co)
collectgarbage()
print("tail_yield_after", w[1] ~= nil)

-- Vararg caller releases varargs on tail call; outer non-tail keeps its own varargs alive.
local function tail_vararg(...)
  w[1] = ...
  return check()
end
print("tail_vararg", tail_vararg({}))

local function outer_vararg(...)
  local r = tail_vararg(...)
  local alive = w[1] ~= nil
  return r, alive
end
print("outer_vararg", outer_vararg({}))

-- Wrapped coroutine held only by a weak table stays alive while running, then collects.
w[7] = coroutine.wrap(function()
  collectgarbage()
  return w[7] ~= nil
end)
print("wrap_self", w[7]())
collectgarbage()
print("wrap_self_after", w[7] ~= nil)

-- Coroutine body function held only in a weak table: stays alive before start and while running,
-- but is released if it tail-calls away.
local function make_co_keep()
  local f = function()
    collectgarbage()
    return w[1] ~= nil
  end
  w[1] = f
  return coroutine.create(f)
end
local co_keep = make_co_keep()
collectgarbage()
print("co_keep_before", w[1] ~= nil)
print("co_keep_during", coroutine.resume(co_keep))
collectgarbage()
print("co_keep_after", w[1] ~= nil)

local function make_co_tail()
  local f = function()
    return check()
  end
  w[1] = f
  return coroutine.create(f)
end
local co_tail = make_co_tail()
collectgarbage()
print("co_tail_before", w[1] ~= nil)
print("co_tail_during", coroutine.resume(co_tail))

-- `pcall(f)` and `xpcall(f, h)` do not retain `f` after `f` tail-calls away (sync and inside coroutines).
w[1] = function() return check() end
print("pcall_tail_self", pcall(w[1]))
w[1] = function() return check() end
print("xpcall_tail_self", xpcall(w[1], tostring))
local co_prot = coroutine.create(function()
  w[1] = function() return check() end
  local a, b = pcall(w[1])
  w[1] = function() return check() end
  local c, d = xpcall(w[1], tostring)
  return a, b, c, d
end)
print("co_prot_tail_self", coroutine.resume(co_prot))

-- Arguments of `coroutine.resume` and `coroutine.wrap` stay alive while the coroutine runs.
local function make_weak_arg()
  local t = {}
  w[1] = t
  return t
end
local co_arg = coroutine.create(function()
  collectgarbage()
  return w[1] ~= nil
end)
print("resume_arg_alive", coroutine.resume(co_arg, make_weak_arg()))
collectgarbage()
print("resume_arg_after", w[1] ~= nil)

local wrap_arg = coroutine.wrap(function()
  collectgarbage()
  return w[1] ~= nil
end)
print("wrap_arg_alive", wrap_arg(make_weak_arg()))
collectgarbage()
print("wrap_arg_after", w[1] ~= nil)

-- Self tail calls through a global, a table field, and an assigned local stay loops past 640,000 rounds
-- even when the function is weakly referenced (and switching closures releases the prior closure).
function spin_global(n)
  if n >= 700000 then
    local t = { n }
    return t[1]
  end
  return spin_global(n + 1)
end
w[8] = spin_global
print("spin_global", spin_global(1))

local spin_box = {}
function spin_box.run(n)
  if n >= 700000 then
    local t = { n }
    return t[1]
  end
  return spin_box.run(n + 1)
end
w[9] = spin_box.run
print("spin_field", spin_box.run(1))

local spin_local
spin_local = function(n)
  if n >= 700000 then
    local t = { n }
    return t[1]
  end
  return spin_local(n + 1)
end
w[10] = spin_local
print("spin_local", spin_local(1))

local cur_closure
local function make_switcher()
  return function(n)
    if n == 0 then
      collectgarbage()
      return w[11] ~= nil, w[12] ~= nil
    end
    local next_f = cur_closure
    cur_closure = nil
    return next_f(n - 1)
  end
end
local sw1, sw2 = make_switcher(), make_switcher()
w[11], w[12] = sw1, sw2
cur_closure = sw2
sw2 = nil
local function call_sw1()
  local f = sw1
  sw1 = nil
  return f(1)
end
print("spin_switch", call_sw1())
cur_closure = nil
collectgarbage()
print("spin_switch_after", w[11] ~= nil, w[12] ~= nil)
