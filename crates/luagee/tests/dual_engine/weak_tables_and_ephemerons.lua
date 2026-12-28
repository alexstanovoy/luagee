-- expect: ok
-- contract: observes_gc
-- Weak values, weak keys, weak kv, depth-60 ephemeron chains, rooted vs unrooted cycles,
-- TrashBag & 2D weak cache, pairs/next mid-iteration GC, non-string/extra __mode, and table.clone.

local tclone = require("table.clone")

-- 1. Weak values collect tables/closures but keep primitives & strings.
local wv = setmetatable({}, { __mode = "v" })
local kept = { tag = "keep" }
wv.kept = kept
wv.gone = { tag = "gone" }
wv.num = 42
wv.bool = true
wv.str = "hello_" .. tostring(123)
collectgarbage("collect")
assert(wv.kept == kept and wv.gone == nil and wv.num == 42 and wv.bool == true and wv.str == "hello_123")

-- 2. Weak keys & weak kv.
local wk = setmetatable({}, { __mode = "k" })
local k_live = { id = 1 }
wk[k_live] = { val = 100 }
wk[{ id = 2 }] = { val = 200 }
wk["str_key"] = { val = 300 }
collectgarbage("collect")
assert(wk[k_live].val == 100 and wk["str_key"].val == 300)
local wk_count = 0
for _ in pairs(wk) do wk_count = wk_count + 1 end
assert(wk_count == 2)

local wkv = setmetatable({}, { __mode = "kv" })
local kv_k, kv_v = { "k" }, { "v" }
wkv[kv_k] = kv_v
wkv[kv_k] = kv_v
wkv[{ "dead_k" }] = kv_v
wkv[kv_k] = kv_v
local k2 = { "k2" }
wkv[k2] = { "dead_v" }
collectgarbage("collect")
assert(wkv[kv_k] == kv_v and wkv[k2] == nil)

-- 3. Forward, reverse, and cross-table ephemeron chains (depth 60).
local function check_chain(reverse)
    local e = setmetatable({}, { __mode = "k" })
    local nodes = {}
    for i = 1, 61 do nodes[i] = { i } end
    if reverse then
        for i = 60, 1, -1 do e[nodes[i]] = nodes[i + 1] end
    else
        for i = 1, 60 do e[nodes[i]] = nodes[i + 1] end
    end
    local head = nodes[1]
    nodes = nil
    collectgarbage("collect")
    local cur, hops = head, 0
    while e[cur] do
        cur = e[cur]
        hops = hops + 1
    end
    assert(hops == 60 and cur[1] == 61)
    head, cur = nil, nil
    collectgarbage("collect")
    assert(next(e) == nil)
end
check_chain(false)
check_chain(true)

-- 4. Unrooted ephemeron cycle is collected; rooted cycle survives.
local ec = setmetatable({}, { __mode = "k" })
do
    local a, b = { "a" }, { "b" }
    ec[a] = b
    ec[b] = a
end
local ra, rb = { "ra" }, { "rb" }
ec[ra] = rb
ec[rb] = ra
rb = nil
collectgarbage("collect")
assert(ec[ra] ~= nil and ec[ec[ra]] == ra)
local ec_cnt = 0
for _ in pairs(ec) do ec_cnt = ec_cnt + 1 end
assert(ec_cnt == 2)

-- 5. TrashBag pattern & non-string / extra __mode chars & self-metatable & table.clone.
local bag = setmetatable({}, { __mode = "v" })
local alive_item = { name = "alive" }
bag[1] = alive_item
bag[2] = { name = "trash" }
collectgarbage("collect")
assert(bag[1] == alive_item and bag[2] == nil)

local non_str_mode = setmetatable({}, { __mode = 123 })
non_str_mode[1] = { "strong" }
collectgarbage("collect")
assert(non_str_mode[1][1] == "strong")

local extra_mode = setmetatable({}, { __mode = "xyzv123" })
extra_mode[1] = { "weak" }
collectgarbage("collect")
assert(extra_mode[1] == nil)

local self_mt = {}
self_mt.__mode = "v"
setmetatable(self_mt, self_mt)
self_mt.temp = { 1 }
collectgarbage("collect")
assert(self_mt.temp == nil)

-- table.clone drops metatable, so cloned weak table becomes strong.
local strong_clone = tclone(wv)
assert(getmetatable(strong_clone) == nil)
strong_clone.temp = { 9 }
collectgarbage("collect")
assert(strong_clone.temp[1] == 9)

print("weak_tables_and_ephemerons", wk_count, ec_cnt, strong_clone.temp[1])
