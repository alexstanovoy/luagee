-- expect: ok
-- contract: in_contract
-- Regression: next(t, -0.0) must canonicalize -0.0 to 0.0 on both unslotted
-- and slotted tables (including after deleting t[0] to a tombstone), matching
-- Lua 5.1's -0.0 == 0.0 key semantics.

local pz = 0.0
local nz = -0.0
assert(1 / pz == math.huge and 1 / nz == -math.huge)

-- 1. Unslotted table with key 0 and another hash key.
local t = {}
t[0] = "zero"
t[10] = "ten"
t["extra"] = "yes"

local k_pz, v_pz = next(t, pz)
local k_nz, v_nz = next(t, nz)
assert(k_pz == k_nz and v_pz == v_nz)
assert(k_nz == 10 and v_nz == "ten")

-- Deleting key 0 via -0.0 leaves a tombstone; next(t, -0.0) must still advance.
t[nz] = nil
local k_del_pz, v_del_pz = next(t, pz)
local k_del_nz, v_del_nz = next(t, nz)
assert(k_del_pz == k_del_nz and v_del_pz == v_del_nz)
assert(k_del_nz == 10 and v_del_nz == "ten")

-- 2. Table populated via -0.0 key must store canonical +0.0 and accept both 0.0 and -0.0 in next().
local t2 = {}
t2[nz] = "from_neg"
t2[20] = "twenty"
local first_k, first_v = next(t2, nil)
assert(first_k == 0 and 1 / first_k == math.huge and first_v == "from_neg")
local after_k, after_v = next(t2, nz)
assert(after_k == 20 and after_v == "twenty")

-- 3. Slotted table with key 0 and hash keys.
local s = { a = 1, b = 2 }
s[0] = "szero"
s[30] = "sthirty"
local sk_pz, sv_pz = next(s, pz)
local sk_nz, sv_nz = next(s, nz)
assert(sk_pz == sk_nz and sv_pz == sv_nz)
assert(sk_nz == 30 and sv_nz == "sthirty")

-- 4. Table with array part + key 0, advancing across array growth inside pairs().
local g = { [0] = "z0", [1] = "a1", [2] = "a2", [99] = "h99" }
local seen = {}
for k, v in pairs(g) do
    seen[#seen + 1] = tostring(k) .. "=" .. v
    if k == 0 then
        g[3] = "a3"
        g[4] = "a4"
    end
end
assert(#seen >= 4)

-- 5. NaN must still be rejected as an invalid key to next().
local ok_nan, err_nan = pcall(next, t, 0 / 0)
assert(not ok_nan and tostring(err_nan):find("invalid key to 'next'", 1, true) ~= nil)

print("EDGE_NEXT_NEGATIVE_ZERO_OK", k_nz, k_del_nz, after_k, sk_nz, ok_nan)
