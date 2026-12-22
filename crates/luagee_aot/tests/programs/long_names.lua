-- Names longer than what is interned, made by the program or written in it, in every way a table is asked.
local N = "a_name_that_is_longer_than_what_is_kept_as_one"
local function made(s) return (s:gsub("_", "_")) end
local function get(t, k) return rawget(t, k) end
local function put(t, k, v) rawset(t, k, v) end
local t = {}
put(t, made("a_name_that_is_longer_than_what_is_kept_as_one"), 1)
print(get(t, "a_name_that_is_longer_than_what_is_kept_as_one"), t.a_name_that_is_longer_than_what_is_kept_as_one, t[N], rawget(t, N))
local function field(t, which)
  local name
  if which == 1 then name = "a_name_that_is_longer_than_what_is_kept_as_one"
  elseif which == 2 then name = "another_name_that_is_longer_than_what_is_kept" end
  return rawget(t, name), t[name]
end
print(field(t, 1)) print(field(t, 2))
local u = {}
u[made("another_name_that_is_longer_than_what_is_kept")] = 2
print(field(u, 1)) print(field(u, 2))
local mt = {}
put(mt, made("__tostring"), function() return "shown" end)
print(tostring(setmetatable({}, mt)))
for k, v in pairs(u) do print(k == "another_name_that_is_longer_than_what_is_kept", v, u[k]) end
local set = {}
for _, k in ipairs({ N, made(N), "x" .. N, N:sub(1) }) do set[k] = (set[k] or 0) + 1 end
print(set[N], set["x" .. N], next({ [made(N)] = 1 }) == N)
local o = { a_name_that_is_longer_than_what_is_kept_as_one = 5 }
print(o[made(N)], o[N], rawget(o, made(N)), get(o, made(N)))
o[made(N)] = 6 print(o.a_name_that_is_longer_than_what_is_kept_as_one)
local x = made(N) print(x == N, x ~= N, x == made(N), ({ [N] = 1 })[x], x < N, x <= N)
