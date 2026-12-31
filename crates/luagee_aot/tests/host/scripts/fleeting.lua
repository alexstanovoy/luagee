-- Objects of the host that nobody keeps: they are finalized while more are made.
local count = ...
for i = 1, count do Make() end
return count
