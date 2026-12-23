-- `tostring` gives a string back as it is, however it is called and whatever the strings' metatable says.
local meta = getmetatable("")
meta.__tostring = function() return "changed" end
local convert = { tostring, tostring }
print(tostring("x"), convert[1]("y"), pcall(tostring, "z"))
print(select(2, pcall(convert[2], 5)), string.format("%s", "w"))
meta.__tostring = nil
