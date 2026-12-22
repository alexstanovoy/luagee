-- Hooks the host calls by name. Every instance of this chunk has globals of its own.
ticks = 0
local history = {}

function OnTick(now, unit)
  ticks = ticks + 1
  history[#history + 1] = now
  if unit then return unit:GetName(), unit:GetHealth() * 2, ticks end
  return nil, 0, ticks
end

function OnFail(what)
  error("cannot " .. what)
end

function OnMissing(options)
  return options.window.width
end

function History()
  return table.concat(history, ",")
end

-- The host was never said to take this one.
function Unannounced(n)
  return n + 1
end
