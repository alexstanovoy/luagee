local prev = ENV_VER
ENV_VER = prev + 1
local env = { ver = ENV_VER, prev = prev, getfenv = getfenv }
setfenv(1, env)
local cur = getfenv(1)
return cur
