use std::cell::Cell;

std::thread_local! {
    static STORAGE_CONSTRUCTIONS: Cell<usize> = const { Cell::new(0) };
}

/// Counts tables built with reserved storage, so that a test sees whether storage was allocated.
pub(super) fn note_storage_construction() {
    STORAGE_CONSTRUCTIONS.with(|count| count.set(count.get() + 1));
}

use super::Table;
use crate::Value;
use crate::heap::KeyHasher;
use crate::value::SlotVal;

#[test]
fn extension_scans_respect_exact_slot_budgets_and_skip_tombstones() {
    let mut table = Table::default();
    let hasher = KeyHasher::new([1, 2]);
    for (key, value) in [
        (1.0, SlotVal::Boolean(false)),
        (2.0, SlotVal::Boolean(true)),
        (3.0, SlotVal::Boolean(true)),
        (-1.0, SlotVal::Boolean(true)),
        (-2.0, SlotVal::Boolean(true)),
        (3.0, SlotVal::Nil),
        (-2.0, SlotVal::Nil),
    ] {
        table
            .set(
                SlotVal::Number(key),
                || hasher.number(key),
                value,
                &hasher,
                &mut |_, _| Ok(()),
            )
            .expect("table write");
    }

    assert_eq!(table.nkeys(2), None);
    assert_eq!(table.nkeys(4), None);
    assert_eq!(table.nkeys(5), Some((3, 5)));
    assert_eq!(table.is_empty_bounded(0), None);
    assert_eq!(table.is_empty_bounded(1), Some((false, 1)));
    assert_eq!(table.is_array_bounded(0), None);
    assert_eq!(table.is_array_bounded(1), Some((false, 1)));
    assert_eq!(table.live_shape(1), None);
    assert_eq!(table.live_shape(3), None);
    assert_eq!(table.live_shape(4), Some((2, 1, 4)));

    let cloned = table.clone_compact(2, 1);
    assert_eq!(
        cloned.array(),
        &[SlotVal::Boolean(false), SlotVal::Boolean(true)]
    );
    assert_eq!(cloned.entry_count(), 1);
    assert_eq!(
        cloned.entry(0),
        (SlotVal::Number(-1.0), SlotVal::Boolean(true))
    );

    table.clear_existing(SlotVal::Number(-1.0), hasher.number(-1.0));
    assert_eq!(table.is_array_bounded(4), None);
    assert_eq!(table.is_array_bounded(5), Some((true, 5)));
    table.clear_existing(SlotVal::Number(1.0), hasher.number(1.0));
    assert_eq!(table.is_empty_bounded(1), None);
    assert_eq!(table.is_empty_bounded(2), Some((false, 2)));
    table.clear_existing(SlotVal::Number(2.0), hasher.number(2.0));
    assert_eq!(table.is_empty_bounded(4), None);
    assert_eq!(table.is_empty_bounded(5), Some((true, 5)));
}

#[test]
fn dense_array_writes_do_not_evaluate_the_hash() {
    let mut table = Table::default();
    let hasher = KeyHasher::new([1, 2]);
    let hashes = Cell::new(0);
    for (key, value) in [(1.0, 10.0), (2.0, 20.0), (1.0, 30.0)] {
        table
            .set(
                SlotVal::Number(key),
                || {
                    hashes.set(hashes.get() + 1);
                    hasher.number(key)
                },
                SlotVal::Number(value),
                &hasher,
                &mut |_, _| Ok(()),
            )
            .expect("array write");
    }
    assert_eq!(hashes.get(), 0, "array storage never needs a key hash");
    assert_eq!(table.get_int(1, &hasher), SlotVal::Number(30.0));
    assert_eq!(table.get_int(2, &hasher), SlotVal::Number(20.0));
}

#[test]
fn sparse_numeric_writes_hash_once_and_still_migrate() {
    let mut table = Table::default();
    let hasher = KeyHasher::new([1, 2]);
    let hashes = Cell::new(0);
    for key in [3.0, 2.0, 1.0] {
        table
            .set(
                SlotVal::Number(key),
                || {
                    hashes.set(hashes.get() + 1);
                    hasher.number(key)
                },
                SlotVal::Number(key * 10.0),
                &hasher,
                &mut |_, _| Ok(()),
            )
            .expect("write");
    }
    assert_eq!(hashes.get(), 2, "the gap entries use the keyed hash part");
    assert_eq!(
        table.array(),
        &[
            SlotVal::Number(10.0),
            SlotVal::Number(20.0),
            SlotVal::Number(30.0)
        ]
    );
}

#[test]
fn nil_at_the_next_array_key_keeps_the_array_hash_gap_empty() {
    let mut table = Table::default();
    let hasher = KeyHasher::new([1, 2]);
    for key in [4.0, 3.0, 1.0] {
        table
            .set(
                SlotVal::Number(key),
                || hasher.number(key),
                SlotVal::Number(key),
                &hasher,
                &mut |_, _| Ok(()),
            )
            .expect("write");
    }
    table
        .set(
            SlotVal::Number(2.0),
            || hasher.number(2.0),
            SlotVal::Nil,
            &hasher,
            &mut |_, _| Ok(()),
        )
        .expect("nil gap write");
    assert_eq!(table.get_int(2, &hasher), SlotVal::Nil);
    assert_eq!(table.get_int(3, &hasher), SlotVal::Number(3.0));
    table
        .set(
            SlotVal::Number(2.0),
            || hasher.number(2.0),
            SlotVal::Number(2.0),
            &hasher,
            &mut |_, _| Ok(()),
        )
        .expect("fill gap and migrate");
    assert_eq!(
        table.array(),
        &[
            SlotVal::Number(1.0),
            SlotVal::Number(2.0),
            SlotVal::Number(3.0),
            SlotVal::Number(4.0)
        ]
    );
}

#[test]
fn next_finds_the_first_live_array_slot_at_each_scan_boundary() {
    let mut table = Table {
        array: vec![SlotVal::Nil; 12],
        ..Table::default()
    };
    let hash = || panic!("an array scan needs no hash");
    for index in 0..table.array.len() {
        table.array.fill(SlotVal::Nil);
        table.array[index] = SlotVal::Boolean(false);
        for limit in [index, table.array.len()] {
            assert!(matches!(
                table.next(SlotVal::Nil, hash, limit),
                Ok((Some((SlotVal::Number(key), SlotVal::Boolean(false))), skipped))
                    if key == (index + 1) as f64 && skipped == index
            ));
        }
        if index > 0 {
            assert!(matches!(
                table.next(SlotVal::Nil, hash, index - 1),
                Err(super::NextError::Unaffordable)
            ));
        }
    }
}

#[test]
fn next_can_return_a_live_hash_entry_after_exactly_as_many_holes_as_fuel_left() {
    let mut table = Table::default();
    let hasher = KeyHasher::new([1, 2]);
    for (key, value) in [
        (1.0, SlotVal::Boolean(true)),
        (2.0, SlotVal::Boolean(true)),
        (-1.0, SlotVal::Boolean(true)),
        (-2.0, SlotVal::Boolean(true)),
        (2.0, SlotVal::Nil),
        (-1.0, SlotVal::Nil),
    ] {
        table
            .set(
                SlotVal::Number(key),
                || hasher.number(key),
                value,
                &hasher,
                &mut |_, _| Ok(()),
            )
            .expect("write");
    }
    let key = SlotVal::Number(1.0);
    assert!(matches!(
        table.next(key, || hasher.number(1.0), 1),
        Err(super::NextError::Unaffordable)
    ));
    assert!(matches!(
        table.next(key, || hasher.number(1.0), 2),
        Ok((Some((SlotVal::Number(-2.0), SlotVal::Boolean(true))), 2))
    ));
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "the next array key has no live hash entry")]
fn nil_gap_write_detects_a_broken_storage_invariant() {
    let hasher = KeyHasher::new([1, 2]);
    let mut table = Table::with_capacity(0, 4);
    table.entries[0] = super::Entry {
        key: SlotVal::Number(1.0),
        value: SlotVal::Number(7.0),
        hash: hasher.number(1.0) as u32,
        head: 0,
        next: 0,
    };
    table.hash_len = 1;
    table.rebuild_buckets();
    let _ = table.set(
        SlotVal::Number(1.0),
        || hasher.number(1.0),
        SlotVal::Nil,
        &hasher,
        &mut |_, _| Ok(()),
    );
}

/// `table.new` hints reserve storage counted before allocation: a 4096-key hint (~196 KB of entries and index)
/// is refused when less room remains under the memory cap.
#[test]
fn table_new_is_refused_by_the_memory_cap_before_allocating_its_storage() {
    let planned_hash = Table::planned_bytes(0, 4096).expect("planned hash");
    for (array, room) in [(4096.0, 100_000), (0.0, planned_hash - 16_000)] {
        table_new_is_refused_before_allocating(array, room);
    }
}

fn table_new_is_refused_before_allocating(array: f64, room: usize) {
    let keys = crate::Keys {
        hash: [193, 271],
        random: 0,
    };
    let mut fresh = crate::Lua::new(crate::Limits::DEFAULT, keys).expect("state");
    fresh.collect().expect("collects");
    // A ceiling (a quarter over the cap) `room` above what a fresh interpreter holds.
    let memory = (fresh.memory() + room) * 4 / 5;
    for (cap, constructions, refused) in
        [(memory, 0, true), (crate::Limits::DEFAULT.memory, 1, false)]
    {
        let mut lua =
            crate::Lua::new(crate::Limits::DEFAULT.with_memory(cap), keys).expect("state");
        let new = lua
            .exec("prepare", b"return require('table.new')")
            .expect("loads table.new")[0];
        STORAGE_CONSTRUCTIONS.with(|count| count.set(0));
        let result = lua.call(new, &[Value::Number(array), Value::Number(4096.0)]);
        assert_eq!(
            matches!(result, Err(crate::Error::Limit(crate::Limit::Memory))),
            refused,
            "cap {cap}: {result:?}"
        );
        assert_eq!(
            STORAGE_CONSTRUCTIONS.with(Cell::get),
            constructions,
            "cap {cap}: storage built"
        );
    }
}

#[test]
fn sliding_window_array_demotes_and_preserves_order_across_gc_modes() {
    use crate::{GcStress, Keys, Limits, Lua};

    let script = br#"
        local q = { tag = "hdr" }
        local head, tail = 1, 0
        local acc = 0
        for i = 1, 200 do
            tail = tail + 1
            q[tail] = { v = i }
            if tail - head >= 8 then
                acc = acc + q[head].v
                q[head] = nil
                head = head + 1
            end
            if i % 25 == 0 then
                local order = {}
                for k, v in pairs(q) do
                    if type(k) == "number" then
                        acc = acc + k + v.v
                    else
                        order[#order + 1] = k
                    end
                end
                assert(#order == 1 and order[1] == "tag")
            end
        end
        return acc
    "#;
    let limits = Limits::DEFAULT
        .with_fuel_per_call(1 << 30)
        .with_fuel_per_tick(1 << 30);
    let mut results = Vec::new();
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        for hash in [[0, 0], [17, 19]] {
            let mut lua = Lua::new(limits, Keys { hash, random: 0 }).expect("state");
            lua.set_gc_stress(stress);
            let out = lua.exec("queue_demote", script).expect("runs");
            results.push(out);
        }
    }
    for out in &results[1..] {
        assert_eq!(out, &results[0]);
    }
}

#[test]
fn sparse_array_demotion_reuses_reserved_hash_storage() {
    let mut table = Table::with_capacity(16, 16);
    let hasher = KeyHasher::new([1, 2]);
    let set = |table: &mut Table, key: f64, value| {
        table
            .set(
                SlotVal::Number(key),
                || hasher.number(key),
                value,
                &hasher,
                &mut |_, bytes| {
                    assert_eq!(bytes, 0, "all storage is already reserved");
                    Ok(())
                },
            )
            .expect("table write");
    };
    for index in 1..=16 {
        set(&mut table, f64::from(index), SlotVal::Boolean(true));
    }
    set(&mut table, -1.0, SlotVal::Boolean(true));
    for index in 1..=12 {
        set(&mut table, f64::from(index), SlotVal::Nil);
    }
    let entries = table.entries.as_ptr();
    let bytes = table.bytes();
    set(&mut table, 17.0, SlotVal::Boolean(true));
    assert!(table.array().is_empty());
    assert_eq!(table.entries.as_ptr(), entries);
    assert_eq!(table.bytes(), bytes);
    assert_eq!(table.get_int(17, &hasher), SlotVal::Boolean(true));
}

#[test]
fn tmcache_and_index_slot_invalidate_on_dynamic_metatable_mutation() {
    use crate::{Keys, Limits, Lua};

    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [97, 131],
            random: 0,
        },
    )
    .unwrap();
    let out = lua
        .exec(
            "tmcache_invalidation",
            br#"
            local mt = {}
            local a = setmetatable({ x = 1 }, mt)
            local b = setmetatable({ x = 1 }, mt)
            -- Prime negative tmcache for __index, __newindex, and __eq.
            assert(a.missing == nil)
            assert(a ~= b)
            a.y = 2
            assert(a.y == 2)

            -- Dynamically attach __eq, __index, and __newindex on the same metatable.
            mt.__eq = function(l, r) return l.x == r.x end
            assert(a == b)

            local methods = { ping = function(self) return self.x + 10 end }
            mt.__index = methods
            assert(a:ping() == 11 and a:ping() == 11)

            -- Rehash metatable with extra keys and verify __index still resolves cleanly.
            for i = 1, 20 do mt["extra_" .. i] = i end
            assert(a:ping() == 11)

            local logged = nil
            mt.__newindex = function(t, k, v) logged = k .. "=" .. tostring(v) end
            a.fresh = 42
            assert(logged == "fresh=42" and rawget(a, "fresh") == nil)

            -- Clearing __eq and __index must take effect immediately.
            mt.__eq = nil
            assert(a ~= b)
            mt.__index = nil
            assert(a.ping == nil)
            return true
        "#,
        )
        .unwrap();
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn pow2_minus_one_delete_insert_triggers_at_most_one_rehash() {
    let mut table = Table::default();
    let hasher = KeyHasher::new([193, 271]);
    for i in 1..=65_535i64 {
        let key = -(i as f64);
        table
            .set(
                SlotVal::Number(key),
                || hasher.number(key),
                SlotVal::Number(i as f64),
                &hasher,
                &mut |_, _| Ok(()),
            )
            .expect("initial fill");
    }
    let mut rehashes = 0usize;
    let mut total_rehash_work = 0u64;
    for step in 0..16_384i64 {
        let del = -((step + 1) as f64);
        let ins = -((65_536 + step) as f64);
        table
            .set(
                SlotVal::Number(del),
                || hasher.number(del),
                SlotVal::Nil,
                &hasher,
                &mut |_, _| Ok(()),
            )
            .expect("delete");
        let mut step_rehashed = false;
        table
            .set(
                SlotVal::Number(ins),
                || hasher.number(ins),
                SlotVal::Number(ins),
                &hasher,
                &mut |work, _| {
                    if work > 0 {
                        step_rehashed = true;
                        total_rehash_work += work;
                    }
                    Ok(())
                },
            )
            .expect("insert");
        if step_rehashed {
            rehashes += 1;
        }
    }
    assert!(
        rehashes <= 1,
        "25% growth slack must prevent per-insert rehash thrashing at 2^16-1: got {rehashes} rehashes"
    );
    assert!(
        table.entries.len() >= 131_072,
        "table must grow to 131,072 slots with >= 25% slack, got {}",
        table.entries.len()
    );
    assert!(
        total_rehash_work <= 262_144,
        "total rehash work must stay O(N), got {total_rehash_work}"
    );
}

#[test]
fn table_clone_of_power_of_two_hash_table_allows_insert_without_rehash() {
    let hasher = KeyHasher::new([1, 2]);
    for n in [4096usize, 65_536] {
        let mut src = Table::with_capacity(0, n);
        for i in 1..=n {
            let key = -(i as f64);
            src.set(
                SlotVal::Number(key),
                || hasher.number(key),
                SlotVal::Number(key),
                &hasher,
                &mut |_, _| Ok(()),
            )
            .expect("seed");
        }
        let mut cloned = src.clone_compact(0, n);
        assert_eq!(
            cloned.entries.len(),
            n * 2,
            "clone of {n}-key hash table must leave growth slack"
        );
        let mut rehashed = false;
        let extra = -((n + 1) as f64);
        cloned
            .set(
                SlotVal::Number(extra),
                || hasher.number(extra),
                SlotVal::Number(extra),
                &hasher,
                &mut |work, _| {
                    if work > 0 {
                        rehashed = true;
                    }
                    Ok(())
                },
            )
            .expect("insert into clone");
        assert!(
            !rehashed,
            "inserting one key into a cloned {n}-key hash table must not rehash"
        );
    }
}
