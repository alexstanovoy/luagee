-- Calls the host makes that end in the middle, and are over for good each time.
local count = ...
local failed = 0
local function calls() Fail() end
for i = 1, count do if Attempt(calls) then failed = failed + 1 end end
return failed
