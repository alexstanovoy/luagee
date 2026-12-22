-- Objects of the host, with methods and operators it wrote.
local p = Point(3, 4)
p:Move(3, 4)
local q = p + Point(0, 5)
local points = { p, q }
collectgarbage()
return p:Length(), q.x, q.y, type(p), tostring(q), points[2] == q, q == Point(6, 13)
