-- Ephemeron chains, cycles, multi-table links, mixed key types, and finalizer interaction.
local function count_entries(t)
  local n = 0
  for _ in pairs(t) do n = n + 1 end
  return n
end

-- Reverse-ordered chain: head keeps every link alive; dropping head collects all.
do
  local e = setmetatable({}, { __mode = "k" })
  local keys = {}
  local depth = 120
  for i = 1, depth do keys[i] = { idx = i } end
  for i = depth - 1, 1, -1 do e[keys[i]] = keys[i + 1] end
  e[keys[depth]] = "tail_" .. depth
  local head = keys[1]
  keys = nil

  collectgarbage("collect")
  local cur = head
  for i = 1, depth - 1 do
    assert(cur and cur.idx == i)
    cur = e[cur]
  end
  assert(cur and cur.idx == depth and e[cur] == "tail_" .. depth)
  print("chain_alive", count_entries(e))

  head, cur = nil, nil
  collectgarbage("collect")
  print("chain_dead", count_entries(e))
end

-- Unrooted cycles across tables, closures, and threads are collected; rooted cycles survive.
do
  local e = setmetatable({}, { __mode = "k" })
  do
    local self_t = { "self" }
    e[self_t] = self_t
    local a, b = { "a" }, { "b" }
    e[a], e[b] = b, a
    local ring = {}
    for i = 1, 20 do ring[i] = { i } end
    for i = 20, 1, -1 do
      local nxt = ring[(i % 20) + 1]
      e[ring[i]] = function() return nxt end
    end
  end
  local root = { "root" }
  do
    local b, c = { "b" }, { "c" }
    e[root], e[b], e[c] = b, c, root
  end
  collectgarbage("collect")
  print("cycles", count_entries(e), e[root][1], e[e[root]][1], e[e[e[root]]] == root)
  root = nil
  collectgarbage("collect")
  print("cycles_cleared", count_entries(e))
end

-- Multi-table reverse chains across all key kinds plus dynamically discovered inner ephemeron table.
do
  local e1 = setmetatable({}, { __mode = "k" })
  local e2 = setmetatable({}, { __mode = "k" })
  local e3 = setmetatable({}, { __mode = "k" })
  local head_u = newproxy(true)
  do
    local fn_k = function() return "fn_ok" end
    local co_k = coroutine.create(function() coroutine.yield(1) end)
    local shared_k = { tag = "shared" }
    local leaf_k = { tag = "leaf" }
    local inner_e = setmetatable({}, { __mode = "k" })
    inner_e[leaf_k] = string.rep("s", 45) .. "_leaf_val"
    e3[co_k] = { shared = shared_k, inner = inner_e }
    e2[shared_k] = leaf_k
    e1[shared_k] = { side = "both" }
    e2[fn_k] = co_k
    e1[head_u] = fn_k
    -- Primitive & string keys always remain alive.
    e1[1] = "num_key"
    e1[true] = "bool_key"
    e1[string.rep("k", 45) .. "_str_key"] = "str_val"
  end
  for _ = 1, 2 do collectgarbage("collect") end
  local fn = e1[head_u]
  local co = e2[fn]
  local pack = e3[co]
  local leaf = e2[pack.shared]
  print(
    "mixed",
    fn(),
    type(co),
    pack.shared.tag,
    e1[pack.shared].side,
    leaf.tag,
    pack.inner[leaf] == string.rep("s", 45) .. "_leaf_val",
    e1[1],
    e1[true],
    e1[string.rep("k", 45) .. "_str_key"]
  )
  head_u, fn, co, pack, leaf = nil, nil, nil, nil, nil
  collectgarbage("collect")
  print("mixed_after", count_entries(e1), count_entries(e2), count_entries(e3))
end

-- Finalizer revival keeps an ephemeron value alive while `__gc` executes.
do
  local side = setmetatable({}, { __mode = "k" })
  local seen = {}
  do
    local u = newproxy(true)
    local k2 = { tag = "chained_from_gc" }
    side[k2] = { msg = "alive_in_gc" }
    side[u] = k2
    getmetatable(u).__gc = function(self)
      local mid = side[self]
      seen[#seen + 1] = mid and mid.tag or "missing_mid"
      seen[#seen + 1] = mid and side[mid] and side[mid].msg or "missing_leaf"
    end
  end
  collectgarbage("collect")
  collectgarbage("collect")
  print("finalizer", table.concat(seen, ","), count_entries(side))
end
