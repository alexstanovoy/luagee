-- Lua 5.3+ native bitwise operators helper (avoids load() in sandboxes without dynamic load).
return {
    band = function(a, b) return a & b end,
    bxor = function(a, b) return a ~ b end,
    rshift = function(a, b) return a >> b end,
}
