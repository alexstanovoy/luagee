-- Verifies values arriving from the host through arguments, returns, globals, and tables.
local arg, tbl = ...
local ret = GiveNan()
local glob = Mode
local from_tbl = tbl.v
local from_arr = tbl[1]
return
  type(arg), arg ~= arg, tostring(arg),
  type(ret), ret ~= ret, tostring(ret),
  type(glob), glob ~= glob, tostring(glob),
  type(from_tbl), from_tbl ~= from_tbl, tostring(from_tbl),
  type(from_arr), from_arr ~= from_arr, tostring(from_arr),
  arg, ret, glob, from_tbl, from_arr
