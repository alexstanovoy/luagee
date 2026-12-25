//! End-to-end tests for deterministic weak tables and ephemerons (`__mode = "k"`, `"v"`, `"kv"`).

use std::sync::Arc;

use luagee::{Error, GcStress, Keys, Limit, Limits, Lua, Value};

const KEYS: Keys = Keys {
    hash: [193, 271],
    random: 42,
};

fn new_lua(limits: Limits) -> Lua {
    Lua::new(limits, KEYS).expect("valid limits")
}

#[test]
fn weak_values_collect_objects_but_keep_primitives_and_strings() {
    let mut lua = new_lua(Limits::DEFAULT);
    let host_ud_alive = lua.vm().userdata(101u64, None, 0).expect("ud alive");
    let host_ud_dead = lua.vm().userdata(202u64, None, 0).expect("ud dead");
    let host_fn_alive = lua
        .function(
            "host_alive",
            Arc::new(|vm, _| vm.results(&[Value::Number(7.0)])),
        )
        .expect("host fn alive");
    let host_fn_dead = lua
        .function(
            "host_dead",
            Arc::new(|vm, _| vm.results(&[Value::Number(8.0)])),
        )
        .expect("host fn dead");
    lua.set_global("ud_alive", host_ud_alive).expect("set");
    lua.set_global("ud_dead", host_ud_dead).expect("set");
    lua.set_global("fn_alive", host_fn_alive).expect("set");
    lua.set_global("fn_dead", host_fn_dead).expect("set");

    let out = lua
        .exec(
            "weak_v",
            b"local w = setmetatable({}, { __mode = 'v' })
              local keep_t = { 'keep' }
              local keep_f = function() return 99 end
              local keep_co = coroutine.create(function() coroutine.yield(1) end)
              coroutine.resume(keep_co)

              -- Primitives and interned strings (value semantics: never collected)
              w[1] = 123
              w[2] = true
              w[3] = false
              w[4] = string.rep('s', 30)
              w.str_hash = string.rep('h', 30)

              -- Live collectable objects
              w[5] = keep_t
              w[6] = keep_f
              w[7] = keep_co
              w[8] = ud_alive
              w[9] = fn_alive

              -- Dead collectable objects (both array and hash parts)
              w[10] = { 'dead_table' }
              w[11] = function() return 0 end
              w[12] = coroutine.create(function() end)
              w[13] = ud_dead
              w[14] = fn_dead
              w.dead_t = { 'dead_hash_table' }
              w.dead_f = function() end
              w.dead_co = coroutine.create(function() end)
              ud_dead = nil
              fn_dead = nil

              -- Strong key keeps identical value alive in __mode='v'
              do
                  local self_t = { 'self_key_strong' }
                  w[self_t] = self_t
              end

              collectgarbage()

              assert(w[1] == 123 and w[2] == true and w[3] == false)
              assert(w[4] == string.rep('s', 30))
              assert(w.str_hash == string.rep('h', 30))
              assert(w[5] == keep_t and w[6] == keep_f and w[7] == keep_co)
              assert(w[8] == ud_alive and w[9] == fn_alive)
              assert(w[10] == nil and w[11] == nil and w[12] == nil)
              assert(w[13] == nil and w[14] == nil)
              assert(w.dead_t == nil and w.dead_f == nil and w.dead_co == nil)

              local self_found = false
              for k, v in pairs(w) do
                  if type(k) == 'table' then
                      assert(k == v and k[1] == 'self_key_strong')
                      self_found = true
                  end
              end
              assert(self_found)
              return true",
        )
        .expect("weak_v");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn weak_keys_and_weak_both_handle_all_types_and_strings() {
    let mut lua = new_lua(Limits::DEFAULT);
    let ud_live = lua.vm().userdata(1u32, None, 0).expect("ud live");
    let ud_dead = lua.vm().userdata(2u32, None, 0).expect("ud dead");
    lua.set_global("ud_live", ud_live).expect("set");
    lua.set_global("ud_dead", ud_dead).expect("set");

    let out = lua
        .exec(
            "weak_k_kv",
            b"local wk = setmetatable({}, { __mode = 'k' })
              local k_tab = { 'kt' }
              local k_fn = function() end
              local k_co = coroutine.create(function() end)
              wk[k_tab] = { 'vt' }
              wk[k_fn] = { 'vf' }
              wk[k_co] = { 'vco' }
              wk[ud_live] = { 'vud' }
              wk[1] = { 'arr_strong' }
              wk[true] = { 'bool_strong' }
              wk[string.rep('k', 25)] = string.rep('v', 25)
              wk[{}] = { 'dead1' }
              wk[function() end] = { 'dead2' }
              wk[coroutine.create(function() end)] = { 'dead3' }
              wk[ud_dead] = { 'dead4' }
              ud_dead = nil

              collectgarbage()

              assert(wk[k_tab][1] == 'vt')
              assert(wk[k_fn][1] == 'vf')
              assert(wk[k_co][1] == 'vco')
              assert(wk[ud_live][1] == 'vud')
              assert(wk[1][1] == 'arr_strong')
              assert(wk[true][1] == 'bool_strong')
              assert(wk[string.rep('k', 25)] == string.rep('v', 25))
              local count = 0
              for _ in pairs(wk) do count = count + 1 end
              assert(count == 7, 'expected 7 surviving entries, got ' .. count)

              local wkv = setmetatable({}, { __mode = 'vk' })
              local live_val = { 'lv' }
              wkv[k_tab] = live_val
              wkv[k_fn] = { 'dead_val_for_live_key' }
              wkv[{}] = live_val
              wkv[string.rep('a', 22)] = string.rep('b', 22)
              wkv[string.rep('c', 22)] = { 'dead_val_for_str_key' }
              wkv[{}] = string.rep('d', 22)
              wkv[1] = live_val
              wkv[2] = { 'dead_arr_val' }
              wkv[3] = string.rep('e', 22)
              collectgarbage()

              assert(wkv[k_tab] == live_val)
              assert(wkv[k_fn] == nil)
              assert(wkv[string.rep('a', 22)] == string.rep('b', 22))
              assert(wkv[string.rep('c', 22)] == nil)
              assert(wkv[1] == live_val and wkv[2] == nil and wkv[3] == string.rep('e', 22))
              local kv_count = 0
              for _ in pairs(wkv) do kv_count = kv_count + 1 end
              assert(kv_count == 4, 'expected 4 surviving kv entries, got ' .. kv_count)
              return true",
        )
        .expect("weak_k_kv");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn ephemeron_chains_of_depth_60_survive_forward_reverse_and_cross_table() {
    let mut lua = new_lua(
        Limits::DEFAULT
            .with_fuel_per_call(20_000_000)
            .with_fuel_per_tick(20_000_000),
    );
    let out = lua
        .exec(
            "ephemeron_chains",
            b"local function test_chain(depth, reverse)
                  local e = setmetatable({}, { __mode = 'k' })
                  local nodes = {}
                  for i = 1, depth do nodes[i] = { idx = i } end
                  if reverse then
                      for i = depth - 1, 1, -1 do e[nodes[i]] = nodes[i + 1] end
                  else
                      for i = 1, depth - 1 do e[nodes[i]] = nodes[i + 1] end
                  end
                  e[nodes[depth]] = 'tail_' .. depth
                  local head = nodes[1]
                  nodes = nil

                  collectgarbage()

                  -- Walk the entire chain from head; every single link must have survived.
                  local cur = head
                  for i = 1, depth - 1 do
                      assert(type(cur) == 'table' and cur.idx == i, 'broken at ' .. i)
                      cur = e[cur]
                  end
                  assert(type(cur) == 'table' and cur.idx == depth)
                  assert(e[cur] == 'tail_' .. depth)

                  -- Drop head: the entire chain must be collected!
                  head, cur = nil, nil
                  collectgarbage()
                  assert(next(e) == nil, 'chain leaked after dropping head')
              end

              test_chain(64, false)
              test_chain(64, true)

              -- Cross-table ephemeron chain + transitively discovered inner ephemeron table!
              local e1 = setmetatable({}, { __mode = 'k' })
              local e2 = setmetatable({}, { __mode = 'k' })
              local head = { id = 'head' }
              do
                  local mid = { id = 'mid' }
                  local leaf = { id = 'leaf' }
                  local hidden_ephem = setmetatable({}, { __mode = 'k' })
                  hidden_ephem[leaf] = { secret = 'found_via_hidden_ephem' }
                  -- Reverse cross-links so convergence requires multiple passes + discovering hidden_ephem.
                  e2[mid] = { next_key = leaf, extra = hidden_ephem }
                  e1[head] = mid
              end
              collectgarbage()
              local mid = e1[head]
              assert(mid and mid.id == 'mid')
              local pack = e2[mid]
              assert(pack and pack.next_key.id == 'leaf')
              assert(pack.extra[pack.next_key].secret == 'found_via_hidden_ephem')

              head, mid, pack = nil, nil, nil
              collectgarbage()
              assert(next(e1) == nil and next(e2) == nil)
              return true",
        )
        .expect("ephemeron chains");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn unrooted_ephemeron_cycles_are_collected_and_rooted_cycles_survive() {
    let mut lua = new_lua(
        Limits::DEFAULT
            .with_fuel_per_call(10_000_000)
            .with_fuel_per_tick(10_000_000),
    );
    let out = lua
        .exec(
            "ephemeron_cycles",
            b"local e = setmetatable({}, { __mode = 'k' })

              -- 1. Self-cycle: a[t] = t
              do
                  local t = { 'self' }
                  e[t] = t
              end

              -- 2. 2-cycle: a -> b -> a
              do
                  local a, b = { 'a' }, { 'b' }
                  e[a] = b
                  e[b] = a
              end

              -- 3. 50-cycle across closures and wrapper tables
              do
                  local ring = {}
                  for i = 1, 50 do ring[i] = { i } end
                  for i = 1, 50 do
                      local nxt = ring[(i % 50) + 1]
                      e[ring[i]] = function() return nxt end
                  end
              end

              -- 4. Rooted cycle: must survive completely!
              local root = { 'rooted_a' }
              do
                  local b = { 'rooted_b' }
                  local c = { 'rooted_c' }
                  e[root] = b
                  e[b] = c
                  e[c] = root
              end

              collectgarbage()

              -- Only the 3 entries of the rooted cycle survive.
              local b = e[root]
              local c = e[b]
              assert(b and b[1] == 'rooted_b')
              assert(c and c[1] == 'rooted_c')
              assert(e[c] == root)
              local n = 0
              for _ in pairs(e) do n = n + 1 end
              assert(n == 3, 'unrooted cycles must be collected, got ' .. n)

              -- Dropping root collects the remaining cycle too.
              root, b, c = nil, nil, nil
              collectgarbage()
              assert(next(e) == nil)
              return true",
        )
        .expect("ephemeron cycles");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn faf_trashbag_and_2d_weak_cache_patterns() {
    let mut lua = new_lua(Limits::DEFAULT);
    let out = lua
        .exec(
            "faf_patterns",
            b"-- Pattern 1: TrashBag (__mode = 'v') tracking live objects in deterministic insertion order
              local bag = setmetatable({}, { __mode = 'v' })
              local live = {}
              for i = 1, 20 do
                  local obj = { id = i }
                  bag['unit_' .. i] = obj
                  if i % 3 == 0 then live[#live + 1] = obj end
              end
              collectgarbage()
              local seen = {}
              for k, v in pairs(bag) do
                  seen[#seen + 1] = k .. '=' .. v.id
              end
              assert(
                  table.concat(seen, ',') == 'unit_3=3,unit_6=6,unit_9=9,unit_12=12,unit_15=15,unit_18=18',
                  table.concat(seen, ',')
              )

              -- Pattern 2: 2D ephemeron cache cache[a][b] = value
              local weak_k_mt = { __mode = 'k' }
              local cache = setmetatable({}, weak_k_mt)
              local function put(a, b, val)
                  local inner = cache[a]
                  if not inner then
                      inner = setmetatable({}, weak_k_mt)
                      cache[a] = inner
                  end
                  inner[b] = val
              end

              local a1, a2 = { 'a1' }, { 'a2' }
              local b1, b2 = { 'b1' }, { 'b2' }
              put(a1, b1, { res = 'a1_b1' })
              put(a1, b2, { res = 'a1_b2' })
              put(a2, b1, { res = 'a2_b1' })

              collectgarbage()
              assert(cache[a1][b1].res == 'a1_b1')
              assert(cache[a1][b2].res == 'a1_b2')
              assert(cache[a2][b1].res == 'a2_b1')

              -- Drop b2: only cache[a1][b2] disappears; a1 and b1 stay intact.
              b2 = nil
              collectgarbage()
              assert(cache[a1][b1].res == 'a1_b1')
              local inner_count = 0
              for _ in pairs(cache[a1]) do inner_count = inner_count + 1 end
              assert(inner_count == 1)

              -- Drop a2: entire cache[a2] inner table disappears.
              a2 = nil
              collectgarbage()
              local outer_count = 0
              for _ in pairs(cache) do outer_count = outer_count + 1 end
              assert(outer_count == 1)

              -- Drop a1: everything disappears.
              a1 = nil
              collectgarbage()
              assert(next(cache) == nil)
              return true",
        )
        .expect("faf patterns");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn pairs_and_next_over_weak_tables_preserve_insertion_order_and_handle_mid_iteration_gc() {
    let mut lua = new_lua(Limits::DEFAULT);
    let out = lua
        .exec(
            "pairs_weak",
            b"-- Mid-iteration GC on weak-value table where values die during traversal
              local wv = setmetatable({}, { __mode = 'v' })
              local refs = {}
              for i = 1, 10 do
                  refs[i] = { id = i }
                  wv['k' .. i] = refs[i]
              end
              local order = {}
              for k, v in pairs(wv) do
                  order[#order + 1] = k .. ':' .. v.id
                  -- Drop the current entry's value AND a future entry's value, then force GC!
                  refs[v.id] = nil
                  if v.id == 2 then refs[3] = nil refs[4] = nil end
                  v = nil
                  collectgarbage()
              end
              -- k3 and k4 were dropped before being visited; all others visited in exact insertion order!
              assert(
                  table.concat(order, ',') == 'k1:1,k2:2,k5:5,k6:6,k7:7,k8:8,k9:9,k10:10',
                  table.concat(order, ',')
              )
              assert(next(wv) == nil)

              -- Mid-iteration GC on weak-both ('kv') table with string keys where value dies mid-loop
              local wkv = setmetatable({}, { __mode = 'kv' })
              local keep = {}
              for i = 1, 6 do
                  keep[i] = { i }
                  wkv['s_' .. i] = keep[i]
              end
              local kv_order = {}
              for k, v in pairs(wkv) do
                  kv_order[#kv_order + 1] = k
                  keep[v[1]] = nil
                  v = nil
                  collectgarbage()
              end
              assert(
                  table.concat(kv_order, ',') == 's_1,s_2,s_3,s_4,s_5,s_6',
                  table.concat(kv_order, ',')
              )
              assert(next(wkv) == nil)

              -- Weak-key table preserves insertion order of surviving object keys across repeated clear/rehash
              local wk = setmetatable({}, { __mode = 'k' })
              local alive = {}
              for i = 1, 30 do
                  local k = { id = i }
                  wk[k] = i
                  if i % 5 == 0 then alive[#alive + 1] = k end
              end
              collectgarbage()
              -- Trigger rehash by inserting more keys
              for i = 1, 40 do wk[{}] = i end
              collectgarbage()
              local ids = {}
              for k, v in pairs(wk) do
                  assert(k.id == v)
                  ids[#ids + 1] = tostring(v)
              end
              assert(table.concat(ids, ',') == '5,10,15,20,25,30', table.concat(ids, ','))
              return true",
        )
        .expect("pairs weak");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn weak_tables_under_incremental_and_full_gc_stress() {
    let script = br#"
        -- Automatic GC detection loops (both `while x[1] do` and `while x[1] ~= nil do`)
        local A = 0
        local x = setmetatable({ [1] = {} }, { __mode = 'kv' })
        while x[1] do
            local s = A .. A .. A .. A
            A = A + 1
        end
        assert(x[1] == nil)

        local y = setmetatable({ [1] = {} }, { __mode = 'v' })
        while y[1] ~= nil do
            local s = A .. A .. A .. A
            A = A + 1
        end
        assert(y[1] == nil)

        -- Stress ephemeron chains, cycles, and mode churn under aggressive GC interleaving
        local wk = setmetatable({}, { __mode = 'k' })
        local wv = setmetatable({}, { __mode = 'v' })
        local wkv = setmetatable({}, { __mode = 'kv' })
        local keep = { id = 0 }
        for round = 1, 30 do
            local prev = keep
            for step = 1, 10 do
                local n = { round = round, step = step }
                wk[prev] = n
                prev = n
            end
            wv[round] = { round }
            wkv[{ round }] = { round }
            do
                local c1, c2 = {}, {}
                wk[c1] = c2
                wk[c2] = c1
            end
            local cur = keep
            for step = 1, 10 do
                cur = wk[cur]
                assert(cur and cur.round == round and cur.step == step)
            end
        end
        collectgarbage()
        local n_wv = 0
        for _ in pairs(wv) do n_wv = n_wv + 1 end
        assert(n_wv == 0)
        assert(next(wkv) == nil)
        return true
    "#;

    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let mut lua = new_lua(
            Limits::DEFAULT
                .with_fuel_per_call(100_000_000)
                .with_fuel_per_tick(100_000_000),
        );
        lua.set_gc_stress(stress);
        let out = lua
            .exec("stress_weak", script)
            .unwrap_or_else(|e| panic!("{stress:?}: {e}"));
        assert_eq!(out, vec![Value::Boolean(true)], "{stress:?}");
    }
}

#[test]
fn hostile_huge_mode_string_charges_fuel_instead_of_free_gc_scanning() {
    let mut lua = new_lua(
        Limits::DEFAULT
            .with_string_length(300_000)
            .with_fuel_per_call(100_000)
            .with_fuel_per_tick(100_000),
    );
    let big = lua.string(&vec![b'x'; 200_000]).expect("big string");
    lua.set_global("big", big).expect("set big");
    lua.begin_tick();
    // Repeatedly assigning a 200 KB `__mode` string must pay ~12,500 fuel per write and hit FuelPerCall.
    let err = lua
        .exec(
            "hostile_mode",
            b"local mt = {}
              for i = 1, 50 do
                  mt.__mode = big
                  mt.__mode = nil
              end",
        )
        .expect_err("must exhaust fuel on huge __mode writes");
    assert_eq!(err, Error::Limit(Limit::FuelPerCall));
}

#[test]
fn non_string_and_extra_mode_characters_and_self_metatable_follow_lua_rules() {
    let mut lua = new_lua(Limits::DEFAULT);
    let out = lua
        .exec(
            "mode_edge_cases",
            b"-- Non-string __mode is ignored (table stays strong)
              local t1 = setmetatable({ {} }, { __mode = 123 })
              local t2 = setmetatable({ {} }, { __mode = true })
              local t3 = setmetatable({ {} }, { __mode = {} })
              -- Extra characters in __mode string are ignored; only presence of 'k' / 'v' matters
              local t4 = setmetatable({ [{}] = 1 }, { __mode = 'xyz_k_abc' })
              local t5 = setmetatable({ {} }, { __mode = '123v456' })
              -- Self-metatable weak table keeps its own string '__mode' field alive!
              local self_k = {}
              self_k.__mode = 'k'
              setmetatable(self_k, self_k)
              self_k[{}] = 'gone'
              local self_kv = {}
              self_kv.__mode = 'kv'
              setmetatable(self_kv, self_kv)
              self_kv[1] = {}

              collectgarbage()

              assert(type(t1[1]) == 'table' and type(t2[1]) == 'table' and type(t3[1]) == 'table')
              assert(next(t4) == nil and t5[1] == nil)
              assert(self_k.__mode == 'k')
              assert(self_kv.__mode == 'kv' and self_kv[1] == nil)
              -- Only '__mode' remains in self_k and self_kv
              local k1, v1 = next(self_k)
              assert(k1 == '__mode' and v1 == 'k' and next(self_k, k1) == nil)
              local k2, v2 = next(self_kv)
              assert(k2 == '__mode' and v2 == 'kv' and next(self_kv, k2) == nil)
              return true",
        )
        .expect("mode edge cases");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn weak_key_table_append_migration_barriers_values_under_gc() {
    for (stress, anchors, tables, fillers) in [
        (GcStress::Off, 2000, 300, 6000),
        (GcStress::Incremental, 120, 40, 300),
        (GcStress::Full, 40, 20, 80),
    ] {
        let script = format!(
            "
            local anchor = {{}}
            for i = 1, {anchors} do
                anchor[i] = {{ i, i + 1, i + 2, i + 3 }}
            end
            collectgarbage('collect')
            local base_kb = collectgarbage('count')
            local ws = {{}}
            for j = 1, {tables} do
                local w = setmetatable({{}}, {{ __mode = 'k' }})
                w[2] = {{ x = j }}
                w[3] = {{ y = j * 2 }}
                ws[j] = w
            end
            _G.ws = ws
            local idx, filler, started_at = 1, {{}}, nil
            for i = 1, {fillers} do
                filler[i] = {{ i, i + 1, i + 2, i + 3 }}
                if collectgarbage('count') >= base_kb * 2 and not started_at then
                    started_at = i
                end
                if started_at and idx <= {tables} and (i - started_at) >= 1 then
                    ws[idx][1] = 'migrate'
                    idx = idx + 1
                end
            end
            while idx <= {tables} do
                ws[idx][1] = 'migrate'
                idx = idx + 1
            end
            collectgarbage('collect')
            for j = 1, {tables} do
                assert(ws[j][1] == 'migrate')
                assert(ws[j][2].x == j)
                assert(ws[j][3].y == j * 2)
            end
            return true
            "
        );
        let mut lua = new_lua(
            Limits::DEFAULT
                .with_fuel_per_call(50_000_000)
                .with_fuel_per_tick(50_000_000),
        );
        lua.set_gc_stress(stress);
        let out = lua
            .exec("weak_append_barrier", script.as_bytes())
            .expect("no gc uaf");
        assert_eq!(out, vec![Value::Boolean(true)], "stress={stress:?}");
    }
}

#[test]
fn table_clone_preserves_weak_metatable_mode() {
    let script = b"
        local clone = require('table.clone')
        for _, mode in ipairs({ 'k', 'v', 'kv' }) do
            local mt = clone({ __mode = mode })
            local t = setmetatable({}, mt)
            local k = { tag = 'k' }
            local v = { tag = 'v' }
            t[k] = v
            if mode == 'k' then
                k = nil
            elseif mode == 'v' then
                v = nil
            else
                k = nil
                v = nil
            end
            collectgarbage('collect')
            collectgarbage('collect')
            assert(next(t) == nil, 'cloned __mode=' .. mode .. ' must collect')
        end
        return true
    ";
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let mut lua = new_lua(Limits::DEFAULT);
        lua.set_gc_stress(stress);
        let out = lua.exec("clone_weak_mt", script).expect("clone weak mt");
        assert_eq!(out, vec![Value::Boolean(true)], "stress={stress:?}");
    }
}

#[test]
fn reverse_ephemeron_chain_scales_linearly_in_fuel() {
    let measure = |n: usize| -> u64 {
        let mut lua = new_lua(
            Limits::DEFAULT
                .with_fuel_per_call(1_000_000_000)
                .with_fuel_per_tick(1_000_000_000),
        );
        let setup = format!(
            "local e = setmetatable({{}}, {{ __mode = 'k' }})
             local keys = {{}}
             for i = 1, {n} do keys[i] = {{ idx = i }} end
             for i = {n} - 1, 1, -1 do e[keys[i]] = keys[i + 1] end
             e[keys[{n}]] = 'tail_' .. {n}
             local head = keys[1]
             keys = nil
             return function()
                 collectgarbage('collect')
                 return head, e
             end, function()
                 local cur = head
                 for i = 1, {n} - 1 do
                     assert(cur and cur.idx == i)
                     cur = e[cur]
                 end
                 assert(cur and cur.idx == {n} and e[cur] == 'tail_' .. {n})
                 head, cur = nil, nil
                 collectgarbage('collect')
                 assert(next(e) == nil)
                 return true
             end"
        );
        let fns = lua.exec("ephe_setup", setup.as_bytes()).expect("setup");
        lua.pin(fns[0]).expect("pin");
        lua.pin(fns[1]).expect("pin");
        lua.collect().expect("pre-collect");
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        lua.call(fns[0], &[]).expect("collect reverse chain");
        let spent = before - lua.tick_fuel_left();
        lua.begin_tick();
        assert_eq!(
            lua.call(fns[1], &[]).expect("verify chain"),
            vec![Value::Boolean(true)]
        );
        spent
    };

    let fuel_2k = measure(2_000);
    let fuel_16k = measure(16_000);
    // 8x chain length must scale linearly (well below 12x), never quadratically (~64x).
    assert!(
        fuel_16k < fuel_2k.saturating_mul(12),
        "reverse ephemeron chain scaled super-linearly: 2k={fuel_2k} fuel, 16k={fuel_16k} fuel"
    );
    assert!(
        fuel_16k < 250_000,
        "16k reverse ephemeron chain spent too much fuel: {fuel_16k}"
    );
}

#[test]
fn ephemeron_all_key_types_shared_keys_cycles_and_stress_modes() {
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let mut lua = new_lua(
            Limits::DEFAULT
                .with_fuel_per_call(200_000_000)
                .with_fuel_per_tick(200_000_000),
        );
        let ud_root = lua.vm().userdata(11u32, None, 0).expect("ud root");
        let ud_mid = lua.vm().userdata(22u32, None, 0).expect("ud mid");
        let ud_dead = lua.vm().userdata(33u32, None, 0).expect("ud dead");
        lua.set_global("ud_root", ud_root).expect("set");
        lua.set_global("ud_mid", ud_mid).expect("set");
        lua.set_global("ud_dead", ud_dead).expect("set");
        lua.set_gc_stress(stress);

        let depth = match stress {
            GcStress::Off => 400,
            GcStress::Incremental => 120,
            GcStress::Full => 32,
        };
        let script = format!(
            "local e1 = setmetatable({{}}, {{ __mode = 'k' }})
             local e2 = setmetatable({{}}, {{ __mode = 'k' }})
             local e3 = setmetatable({{}}, {{ __mode = 'k' }})

             -- Cross-table reverse chain mixing tables, functions, threads, userdata, and dynamic strings.
             local fn_key = function() return 'fn_ok' end
             local co_key = coroutine.create(function() coroutine.yield(1) end)
             local tail_str = string.rep('z', 48) .. '_unique_tail'
             local shared_k = {{ tag = 'shared' }}
             local leaf_k = {{ tag = 'leaf' }}

             -- Insert in strict reverse dependency order across three tables.
             e3[leaf_k] = tail_str
             e2[shared_k] = {{ leaf = leaf_k }}
             e1[shared_k] = {{ shared_side = 'kept' }}
             e3[co_key] = shared_k
             e2[fn_key] = co_key
             e1[ud_mid] = fn_key
             e1[ud_root] = ud_mid

             -- Unrooted reverse chain and cycle across all key kinds.
             do
                 local d_fn = function() end
                 local d_co = coroutine.create(function() end)
                 local d_t1, d_t2 = {{ 1 }}, {{ 2 }}
                 e1[d_t1] = d_t2
                 e2[d_t2] = d_fn
                 e3[d_fn] = d_co
                 e1[d_co] = d_t1
                 e2[ud_dead] = {{ 'dead_ud_val' }}
             end

             -- Reverse chain of {depth} nodes.
             local nodes = {{}}
             for i = 1, {depth} do nodes[i] = {{ i = i }} end
             for i = {depth} - 1, 1, -1 do e1[nodes[i]] = nodes[i + 1] end
             e1[nodes[{depth}]] = string.rep('t', 40) .. {depth}
             local chain_head = nodes[1]
             nodes = nil

             -- Primitive & string keys always survive.
             e1['str_k_' .. {depth}] = {{ from_str = true }}
             e1[42] = {{ from_num = true }}
             e1[true] = {{ from_bool = true }}

             -- Drop everything except ud_root and chain_head.
             ud_mid, ud_dead, fn_key, co_key, shared_k, leaf_k, tail_str = nil, nil, nil, nil, nil, nil, nil

             for _ = 1, 3 do collectgarbage('collect') end

             local mid = e1[ud_root]
             assert(mid ~= nil)
             local fn = e1[mid]
             assert(fn() == 'fn_ok')
             local co = e2[fn]
             assert(type(co) == 'thread')
             local sk = e3[co]
             assert(sk and sk.tag == 'shared')
             assert(e1[sk] and e1[sk].shared_side == 'kept')
             local lk = e2[sk].leaf
             assert(lk and lk.tag == 'leaf')
             assert(e3[lk] == string.rep('z', 48) .. '_unique_tail')

             local cur = chain_head
             for i = 1, {depth} - 1 do
                 assert(cur and cur.i == i)
                 cur = e1[cur]
             end
             assert(cur and cur.i == {depth} and e1[cur] == string.rep('t', 40) .. {depth})
             assert(e1['str_k_' .. {depth}].from_str == true)
             assert(e1[42].from_num == true)
             assert(e1[true].from_bool == true)

             -- Count surviving entries in e2 and e3 (unrooted cycles & dead userdata must be gone).
             local c2, c3 = 0, 0
             for _ in pairs(e2) do c2 = c2 + 1 end
             for _ in pairs(e3) do c3 = c3 + 1 end
             assert(c2 == 2, 'e2 expected 2, got ' .. c2)
             assert(c3 == 2, 'e3 expected 2, got ' .. c3)

             -- Drop roots and verify everything collectable disappears.
             ud_root, chain_head, mid, fn, co, sk, lk, cur = nil, nil, nil, nil, nil, nil, nil, nil
             collectgarbage('collect')
             collectgarbage('collect')
             assert(next(e2) == nil and next(e3) == nil)
             local c1 = 0
             for _ in pairs(e1) do c1 = c1 + 1 end
             assert(c1 == 3, 'only primitive/string keys remain in e1, got ' .. c1)
             return true"
        );
        let out = lua
            .exec("ephem_comprehensive", script.as_bytes())
            .expect("comprehensive ephemeron test");
        assert_eq!(out, vec![Value::Boolean(true)], "stress={stress:?}");
    }
}

#[test]
fn power_of_two_ephemeron_waitlist_and_shared_key_memory_stay_bounded() {
    // Power-of-two waiting keys with wake+insert pairs surviving across repeated collections.
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_memory(32 << 20)
            .with_fuel_per_call(500_000)
            .with_fuel_per_tick(10_000_000),
        Keys {
            hash: [11, 23],
            random: 37,
        },
    )
    .expect("lua");
    let fns = lua
        .exec(
            "persist",
            b"local FULL, PAIRS = 16384, 8000
              local e = setmetatable({}, { __mode = 'k' })
              local live, last = {}, {}
              local w, n, u, x = {}, {}, {}, {}
              local i, stage = 1, 1
              return function()
                  while stage == 1 do
                      local k = {} w[i] = k e[k] = u i = i + 1
                      if i > FULL then stage, i = 2, 1 return stage end
                  end
                  while stage == 2 do
                      local l, k = {}, {}
                      live[i] = l n[i] = k
                      e[l] = w[i] e[k] = x i = i + 1
                      if i > PAIRS then
                          stage = 3
                          e[last] = { w, n, u, x }
                          w, n, u, x = nil, nil, nil, nil
                          return stage
                      end
                  end
              end, function() collectgarbage() return e[last] ~= nil and #live == PAIRS end",
        )
        .expect("load persist");
    for &f in &fns {
        lua.pin(f).expect("pin");
    }
    loop {
        lua.begin_tick();
        let res = lua.call(fns[0], &[]).expect("build step");
        if res == vec![Value::Number(3.0)] {
            break;
        }
    }
    for _ in 0..3 {
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let out = lua.call(fns[1], &[]).expect("collect persist");
        let spent = before - lua.tick_fuel_left();
        assert_eq!(out, vec![Value::Boolean(true)]);
        assert!(
            spent < 200_000,
            "persistent pow2 waitlist collection spent {spent} fuel"
        );
    }

    // Shared unmarked keys across many weak tables must keep waitlist storage well inside the cap ceiling.
    let cap = 34 << 20;
    let mut mem_lua = Lua::new(
        Limits::DEFAULT
            .with_memory(cap)
            .with_fuel_per_call(20_000_000)
            .with_fuel_per_tick(u64::MAX),
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("mem_lua");
    let out = mem_lua
        .exec(
            "waitmem",
            b"local KEYS, TABLES = 512, 1030
              local mode = { __mode = 'k' }
              local hold = {}
              do
                  local x = {}
                  local keys = {}
                  for i = 1, KEYS do keys[i] = {} end
                  for j = 1, TABLES do
                      local t = setmetatable({}, mode)
                      hold[j] = t
                      for i = 1, KEYS do t[keys[i]] = x end
                  end
              end
              collectgarbage()
              return #hold, next(hold[1]) == nil",
        )
        .expect("waitmem succeeds inside 34 MiB cap");
    assert_eq!(out, vec![Value::Number(1030.0), Value::Boolean(true)]);
    assert!(mem_lua.memory() <= cap);
}
