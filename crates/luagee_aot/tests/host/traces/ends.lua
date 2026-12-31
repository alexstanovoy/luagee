-- Ends with an error that came through the host, or with the host's own.
local how = ...

local function raises()
  error("inner")
end

local function ends()
  Subscribe("raises", raises)
  if how == "passed" then
    Call("raises")
  end
  Instead(raises)
end

ends()
