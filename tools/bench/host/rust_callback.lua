local step = host_step
local total = 0
for i = 1, 500000 do
    total = (total + step(i)) % 1000000007
end
return total
