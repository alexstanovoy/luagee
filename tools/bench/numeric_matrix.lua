-- Apply a 2D matrix and integrate position with exact, bounded integer arithmetic.
local x, y, vx, vy, sum = 11, 29, 3, 7, 0
for i = 1, 3000000 do
    vx, vy = (3 * vx + 2 * vy + i) % 1021, (vx + 5 * vy) % 1021
    x, y = (x + vx) % 8191, (y + vy) % 8191
    sum = (sum + x * y) % 1000000007
end
print(sum, x, y)
