-- An error object that ends the program is not asked for its text.
print("before")
error(setmetatable({}, { __tostring = function() print("asked") return "text" end }))
