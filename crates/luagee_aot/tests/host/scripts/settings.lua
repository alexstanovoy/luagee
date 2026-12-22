-- A chunk that runs with the program's own globals.
Version = 0

function Reload(from)
  Version = from + 1
  Shown = (Mode or "slow") .. " " .. Version
  return Version
end
