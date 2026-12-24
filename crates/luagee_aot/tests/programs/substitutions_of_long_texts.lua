-- The string, the pattern and the replacement may be too long for one string together: only the result has to be one.
local half = 5 * 2 ^ 19
local as, bs, zs = ("a"):rep(half), ("b"):rep(half), ("z"):rep(half)
local gsub, z = string.gsub, ("z"):rep(#"z")

local function show(fine, text, count)
  print(fine, #text, fine and text:sub(1, 3) .. text:sub(-3) or text, count)
end

-- No match.
show(pcall(gsub, as, z, bs))
show(pcall(gsub, "a", zs, bs))
show(pcall(gsub, as, zs, bs))
show(pcall(gsub, as, "^" .. z, bs))
show(pcall(gsub, as, zs, function() return bs end))
show(pcall(gsub, as, zs, { a = bs }))
show(pcall(gsub, as, "a", bs, 0))

-- Some, and a result that fits.
show(pcall(gsub, as .. z, z, "b"))
show(pcall(gsub, as .. z, ("a*"):rep(#z), bs))
show(pcall(gsub, as, ("a"):rep(half - 1), bs))
show(pcall(gsub, zs, zs, bs))
show(pcall(gsub, as, as, function(all) return #all .. "" end))
show(pcall(gsub, as, as, { [as] = bs }))

-- A result that does not.
show(pcall(gsub, as .. z, z, bs))
show(pcall(gsub, as .. z, z, function() return bs end))
show(pcall(gsub, "zz", z, bs))
show(pcall(gsub, as, "a+", "%0%0"))
