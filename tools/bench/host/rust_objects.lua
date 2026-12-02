local object, state = host_object, {value = 11}
local total = 0
for i = 1, 250000 do
    total = (total + object:step(state, i % 17)) % 1000000007
end
return total + state.value
