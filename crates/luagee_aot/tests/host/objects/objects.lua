-- What the host wrote for its objects, in a program that is told it is given nothing but values of the host's own.
local p, q = Point(3, 4), Point(3, 4)
local function same(a, b) return a == b end
local count = 0
for i = 1, 3 do
  if p == q then count = count + 1 end
end
local moved = Point(1, 2)
moved.x = 7
local pair = { 3, 4, kind = "pair", open = true }
pair.kind = pair.kind .. "s"
return p == q, not (p ~= q), p ~= Point(4, 3), same(p, q), not same(p, 3), not same(nil, p), not same(p, "p"), count == 3,
  not rawequal(p, q), p + q == Point(6, 8), p < Point(6, 8), not (p > q), p <= q, p >= q, -p == Point(-3, -4), #p == 2,
  p .. "!" == "(3, 4)!", "at " .. p == "at (3, 4)", p(2) == Point(6, 8), moved == Point(7, 2), moved.x == 7,
  p:Length() == 5, p.missing == nil, List(pair) == "1=3 2=4 kind=pairs open=true", pair.kind == "pairs"
