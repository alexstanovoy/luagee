-- expect: ok
-- limits: memory=524288
-- contract: observes_gc
-- gc_stress: no
-- GC / weak-table / ephemeron / __gc finalizer stress under a tight 512 KiB memory cap.

local finalizer_count = 0
local finalized_ids = 0

-- 1. Weak-v, weak-k, weak-kv, and multi-hop ephemeron chains under repeated allocation pressure.
local wv = setmetatable({}, { __mode = "v" })
local wk = setmetatable({}, { __mode = "k" })
local wkv = setmetatable({}, { __mode = "kv" })
local eph = setmetatable({}, { __mode = "k" })

local anchor_v = { tag = "alive_v" }
local anchor_k = { tag = "alive_k" }
local anchor_chain = { id = 0 }
wv.keep = anchor_v
wk[anchor_k] = { payload = "kept" }

-- Live 8-hop ephemeron chain anchored only at anchor_chain.
do
    local prev = anchor_chain
    for i = 1, 8 do
        local nxt = { id = i }
        eph[prev] = { next = nxt, hop = i }
        prev = nxt
    end
end

for round = 1, 25 do
    -- Ephemeral weak entries & dead ephemeron chains that must be reclaimed to stay under 512 KiB.
    for j = 1, 30 do
        local tmp_v = { r = round, j = j, pad = string.rep("x", 96) }
        wv["t" .. j] = tmp_v
        local tmp_k = { r = round, j = j }
        wk[tmp_k] = { data = string.rep("y", 96) }
        wkv[tmp_k] = tmp_v
    end

    -- Dead 6-hop ephemeron chain (unanchored).
    do
        local prev = { dead = 0 }
        for hop = 1, 6 do
            local nxt = { dead = hop, pad = string.rep("z", 64) }
            eph[prev] = { next = nxt }
            prev = nxt
        end
    end

    -- Finalized proxies with __len + __gc.
    local p = newproxy(true)
    local pmt = getmetatable(p)
    local rid = round
    pmt.__len = function() return rid * 3 end
    pmt.__gc = function()
        finalizer_count = finalizer_count + 1
        finalized_ids = finalized_ids + rid
    end
    assert(#p == round * 3)

    if round % 5 == 0 then
        collectgarbage("collect")
    end
end

collectgarbage("collect")
collectgarbage("collect")

-- Anchored values and full 8-hop live ephemeron chain must survive intact.
assert(wv.keep == anchor_v)
assert(wk[anchor_k] ~= nil and wk[anchor_k].payload == "kept")

local cur = anchor_chain
local hops = 0
while eph[cur] ~= nil do
    hops = hops + 1
    assert(eph[cur].hop == hops)
    cur = eph[cur].next
end
assert(hops == 8 and cur.id == 8)

-- Dead entries must be cleared.
local wk_live, wv_live, wkv_live = 0, 0, 0
for _ in pairs(wk) do wk_live = wk_live + 1 end
for _ in pairs(wv) do wv_live = wv_live + 1 end
for _ in pairs(wkv) do wkv_live = wkv_live + 1 end
assert(wk_live == 1 and wv_live == 1 and wkv_live == 0)
assert(finalizer_count == 25 and finalized_ids == 325)

print("edge_gc_weak_ephemeron_tight_cap", hops, finalizer_count, finalized_ids)
