use std::sync::Arc;

use super::{Arena, Heap, Phase, TABLE_SIZE};
use crate::value::{LOCAL_HANDLE_BYTES, LocalHandle};
use crate::{Error, Keys, Limit, Limits, Lua};

fn four_slot_heap(cap: usize) -> Heap {
    let mut heap = Heap::new(cap, [1, 2], 1);
    heap.fuel.left = 1_000;
    for _ in 0..4 {
        heap.new_table(0, 0).expect("four initial tables fit");
    }
    assert_eq!(
        heap.fuel.left, 1_000,
        "geometric growth has no fallback charge"
    );
    assert_eq!(heap.tables.slot_capacity(), 4);
    heap
}

#[test]
fn capped_table_arena_growth_prepays_its_exact_relocation_budget() {
    // Cap = 500 -> ceiling = 625. Four live tables take 4 * 96 = 384 bytes plus 40 bytes of directory/free
    // metadata (424 total), leaving room = 201 bytes: capped growth shares half the room with sibling arenas,
    // fitting (201 / 2) / 100 = 1 slot (4 -> 5) without charging layout-dependent relocation fuel.
    let cap = 500;
    let mut heap = four_slot_heap(cap);
    let before = heap.memory;
    heap.fuel.left = 0;
    heap.new_table(0, 0)
        .expect("capped table arena growth fits memory ceiling");
    assert_eq!(heap.fuel.left, 0);
    assert_eq!(heap.tables.slot_capacity(), 5);
    assert_eq!(heap.memory, before + TABLE_SIZE);
}

/// The string arena grows through the same reservation without charging internal relocation fuel.
#[test]
fn capped_string_arena_growth_prepays_its_relocation_from_the_call_fuel() {
    let mut heap = Heap::new(1 << 20, [1, 2], 1);
    heap.fuel.left = 1_000;
    for name in [b"a", b"b", b"c", b"d"] {
        heap.intern(name).expect("four strings fit");
    }
    assert_eq!(heap.fuel.left, 1_000);
    // Room under the ceiling for the next string's byte and one shared capped slot (capacity 4 -> 5),
    // not the four a doubling wants.
    let target = heap.total_memory() + 1 + 2 * (super::STRING_OVERHEAD + 4) + 8;
    heap.cap = (0..target)
        .find(|cap| cap + cap / 4 >= target)
        .expect("a cap");
    heap.fuel.left = 0;
    heap.intern(b"e")
        .expect("capped string arena growth fits memory ceiling");
    assert_eq!(heap.fuel.left, 0);
    assert_eq!(heap.strings.slot_capacity(), 5);
}

#[test]
fn string_index_growth_requires_fuel_before_mutation() {
    for hash in [[0, 0], [1, 2], [u64::MAX; 2]] {
        let mut heap = Heap::new(1 << 20, hash, 1);
        heap.fuel.left = 0;
        let capacity = heap.intern.len();
        let initial: Vec<_> = (0..capacity / 2)
            .map(|i| heap.intern(&i.to_le_bytes()).expect("the index has room"))
            .collect();
        heap.intern(b"new string")
            .expect("intern index grows with zero layout fuel");
        assert_eq!(heap.fuel.left, 0);
        assert_eq!(heap.intern.len(), capacity * 2);
        for (i, id) in initial.into_iter().enumerate() {
            assert_eq!(heap.intern(&i.to_le_bytes()).expect("interned string"), id);
        }
    }
}

#[test]
fn table_arena_refuses_before_work_when_no_new_slot_fits() {
    // Cap = 364 -> ceiling = 455: four live tables (384 bytes) fit with 71 bytes left (< TABLE_SIZE = 96).
    let mut heap = four_slot_heap(TABLE_SIZE * 19 / 5);
    let before = heap.memory;
    heap.fuel.left = 1_000;
    let result = heap.new_table(0, 0);
    assert!(matches!(result, Err(crate::LuaError::Limit(Limit::Memory))));
    assert_eq!(
        heap.fuel.left, 1_000,
        "zero-growth refusal precedes relocation work"
    );
    assert_eq!(heap.memory, before);
    assert_eq!(heap.tables.slot_capacity(), 4);
}

fn arena_caps() -> [usize; 3] {
    // Preserve the arena-slot pressure of the original 7/14/28 MiB regressions as the header changes.
    [7, 14, 28].map(|mib| ((mib << 20) / 104) * TABLE_SIZE)
}

fn arena_interpreter(memory: usize) -> Lua {
    Lua::new(
        Limits::DEFAULT
            .with_memory(memory)
            .with_fuel_per_call(5_000_000)
            .with_fuel_per_tick(5_000_000),
        Keys {
            hash: [193, 271],
            random: 0,
        },
    )
    .expect("state")
}

#[test]
fn garbage_tables_exhaust_fuel_without_false_memory_errors_at_arena_growth_boundaries() {
    let mut failures = Vec::new();
    for memory in arena_caps() {
        let mut lua = arena_interpreter(memory);
        let result = lua.exec("garbage", b"while true do local t={} end");
        if !matches!(result, Err(Error::Limit(Limit::FuelPerCall))) {
            failures.push(format!("memory={memory}: {result:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Every arena grows through the same reservation: a garbage loop near the cap ends by fuel, not by a doubling that
/// does not fit. The caps sit inside the bands where uncapped doubling failed, scaled with each arena's slot size.
#[test]
fn garbage_functions_cells_and_coroutines_exhaust_fuel_without_false_memory_errors() {
    let scaled =
        |quarter_mib: usize, slot: usize, original: usize| ((quarter_mib << 18) / original) * slot;
    let functions = [12, 22, 44, 88].map(|q| scaled(q, super::FUNCTION_SIZE, 80));
    let coroutines = [9, 18, 36, 72].map(|q| scaled(q, crate::vm::THREAD_BYTES, 256));
    let cells = [8].map(|q| scaled(q, super::CELL_SIZE, 32));
    let mut failures = Vec::new();
    for (caps, source) in [
        (
            &functions[..],
            &b"while true do local f=function() return 1 end end"[..],
        ),
        (
            &coroutines[..],
            &b"local f=function() end while true do local co=coroutine.create(f) end"[..],
        ),
        (
            &cells[..],
            &b"while true do local x=1 local f=function() return x end end"[..],
        ),
    ] {
        for &memory in caps {
            let result = arena_interpreter(memory).exec("garbage", source);
            if !matches!(result, Err(Error::Limit(Limit::FuelPerCall))) {
                failures.push(format!(
                    "memory={memory}, {}: {result:?}",
                    String::from_utf8_lossy(source)
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn native_and_host_table_creators_share_the_same_arena_reservation_guard() {
    for memory in arena_caps() {
        for source in [
            &b"local new=require('table.new'); while true do local t=new(0,0) end"[..],
            &b"while true do local t=debug.getinfo(1,'S') end"[..],
            &b"while true do make_table() end"[..],
        ] {
            let mut lua = arena_interpreter(memory);
            let function = lua
                .function(
                    "make_table",
                    Arc::new(|vm, _| {
                        vm.new_table()?;
                        vm.results(&[])
                    }),
                )
                .expect("callback");
            lua.set_global("make_table", function).expect("install");
            let result = lua.exec("garbage", source);
            assert!(
                matches!(result, Err(Error::Limit(Limit::FuelPerCall))),
                "memory={memory}, source={}: {result:?}",
                String::from_utf8_lossy(source)
            );
        }
    }
}

#[test]
fn host_allocation_keeps_unpinned_temporaries_live_without_collecting() {
    let mut lua = arena_interpreter(arena_caps()[0]);
    let first;
    {
        let vm = lua.vm();
        first = vm.new_table().expect("first table");
        let mut refused = false;
        for _ in 0..100_000 {
            if vm.new_table().is_err() {
                refused = true;
                break;
            }
        }
        assert!(
            refused,
            "bounded setup refuses instead of allocating forever"
        );
    }
    assert!(
        lua.vm().raw_get(first, crate::Value::Number(1.0)).is_ok(),
        "allocation alone did not collect the unpinned temporary"
    );
}

std::thread_local! {
    static NUMERIC_HASHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static QUARANTINE_SCAN_STEPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(super) fn note_numeric_hash() {
    NUMERIC_HASHES.with(|count| count.set(count.get() + 1));
}

#[inline]
pub(super) fn record_quarantine_scan(steps: usize) {
    QUARANTINE_SCAN_STEPS.with(|c| c.set(c.get() + steps as u64));
}

pub(super) fn take_quarantine_scan_steps() -> u64 {
    QUARANTINE_SCAN_STEPS.with(|c| c.replace(0))
}

#[test]
fn vm_dense_numeric_writes_do_not_hash_array_keys() {
    let mut lua = crate::Lua::new(
        crate::Limits::DEFAULT,
        crate::Keys {
            hash: [193, 271],
            random: 0,
        },
    )
    .expect("state");
    let function = lua
        .load("array", b"local t={} for i=1,1000 do t[i]=i end")
        .expect("compile");
    NUMERIC_HASHES.with(|count| count.set(0));
    lua.call(function, &[]).expect("dense writes");
    assert_eq!(
        NUMERIC_HASHES.with(std::cell::Cell::get),
        0,
        "the production heap write path defers numeric hashing"
    );
}

#[test]
fn exhausted_generations_retire_the_slot_instead_of_reusing_old_handles() {
    let mut arena = Arena::<i32>::default();
    let original = arena.insert(17);
    arena.begin_collection();
    arena.sweep(usize::MAX, |_| 0, |_, _| {});
    arena.end_sweep(0);
    arena.slot_mut(original.index() as usize).generation = u32::MAX - 1;
    let last = arena.insert(29);
    let last_handle = arena.full_handle(last, 0);
    assert_eq!(last_handle.generation(), u32::MAX);
    assert_eq!(last.gen16(), u32::MAX as u16);
    arena.begin_collection();
    arena.sweep(usize::MAX, |_| 0, |_, _| {});
    arena.end_sweep(0);
    let replacement = arena.insert(41);
    assert_ne!(last.index(), replacement.index());
    assert!(arena.try_get(last_handle, Phase::Idle).is_none());
}

#[test]
fn shrinking_arena_reclaims_capacity_without_reusing_stale_generations() {
    let mut arena = Arena::<usize>::new(1);
    let mut handles = Vec::new();
    for i in 0..512 {
        handles.push(arena.insert(i));
    }
    let victim = handles[300];
    let victim_handle = arena.full_handle(victim, 1);
    arena.begin_collection();
    arena.sweep(usize::MAX, |_| 0, |_, _| {});
    assert!(arena.reclaim_work(false).is_some());
    arena.shrink();
    arena.end_sweep(0);
    assert_eq!(arena.slot_capacity(), 0);
    assert_eq!(arena.free.capacity(), 0);
    for i in 0..512 {
        let fresh = arena.insert(i);
        assert!(arena.full_generation(fresh) > victim_handle.generation());
    }
    assert!(arena.try_get(victim_handle, Phase::Idle).is_none());
}

#[test]
fn try_get_rejects_condemned_slots_only_during_sweeping() {
    let mut arena = Arena::<i32>::new(1);
    let kept_early = arena.insert(10);
    let dead_early = arena.insert(20);
    let kept_late = arena.insert(30);
    let dead_late = arena.insert(40);
    let kept_early_h = arena.full_handle(kept_early, 1);
    let dead_early_h = arena.full_handle(dead_early, 1);
    let kept_late_h = arena.full_handle(kept_late, 1);
    let dead_late_h = arena.full_handle(dead_late, 1);

    arena.begin_collection();
    arena.mark_black(kept_early);
    arena.mark_black(kept_late);

    // During Marking, nothing is swept yet: even unmarked slots remain visible.
    assert_eq!(arena.try_get(dead_early_h, Phase::Marking), Some(&20));
    assert_eq!(arena.try_get(dead_late_h, Phase::Marking), Some(&40));

    // At the start of Sweeping (cursor = 0): unmarked slots are condemned, marked slots are live.
    assert_eq!(arena.try_get(kept_early_h, Phase::Sweeping), Some(&10));
    assert_eq!(arena.try_get(dead_early_h, Phase::Sweeping), None);
    assert_eq!(arena.try_get_mut(dead_late_h, Phase::Sweeping), None);
    assert_eq!(
        arena.try_get_mut(kept_late_h, Phase::Sweeping),
        Some(&mut 30)
    );

    // Sweep the first two slots (cursor = 2): kept_early was swept (unmarked now, < cursor -> live),
    // dead_early was freed, kept_late is still marked (>= cursor -> live), dead_late is still condemned.
    arena.sweep(2, |_| 0, |_, _| {});
    assert_eq!(arena.try_get(kept_early_h, Phase::Sweeping), Some(&10));
    assert_eq!(arena.try_get(dead_early_h, Phase::Sweeping), None);
    assert_eq!(arena.try_get(kept_late_h, Phase::Sweeping), Some(&30));
    assert_eq!(arena.try_get(dead_late_h, Phase::Sweeping), None);

    // New slot reusing dead_early (< cursor, born unmarked) and new slot pushed at end (>= cursor, born marked) are both live.
    let born_below = arena.insert(50);
    let born_below_h = arena.full_handle(born_below, 1);
    assert!((born_below.index() as usize) < arena.swept_cursor());
    assert_eq!(arena.try_get(born_below_h, Phase::Sweeping), Some(&50));
    let born_above = arena.insert(60);
    let born_above_h = arena.full_handle(born_above, 1);
    assert!((born_above.index() as usize) >= arena.swept_cursor());
    assert_eq!(arena.try_get(born_above_h, Phase::Sweeping), Some(&60));

    // Finish sweeping this arena (swept = usize::MAX): all surviving/new objects remain live even while other arenas sweep.
    arena.sweep(usize::MAX, |_| 0, |_, _| {});
    arena.end_sweep(0);
    assert_eq!(arena.try_get(kept_early_h, Phase::Sweeping), Some(&10));
    assert_eq!(arena.try_get(kept_late_h, Phase::Sweeping), Some(&30));
    assert_eq!(arena.try_get(born_below_h, Phase::Sweeping), Some(&50));
    assert_eq!(arena.try_get(born_above_h, Phase::Sweeping), Some(&60));
    assert_eq!(arena.try_get(dead_late_h, Phase::Sweeping), None);
}

#[test]
fn shrinking_an_arena_reclaims_interior_empty_pages_pinned_by_a_live_tail() {
    let mut arena = Arena::<usize>::new(1);
    let handles: Vec<_> = (0..1024).map(|value| arena.insert(value)).collect();
    let tail_live = handles[1023];
    let interior_victim = handles[100];
    let interior_victim_h = arena.full_handle(interior_victim, 1);
    arena.begin_collection();
    arena.mark_black(tail_live);
    arena.sweep(usize::MAX, |_| 0, |_, _| {});
    assert!(arena.reclaim_work(false).is_some());
    arena.shrink();
    arena.end_sweep(0);
    // Pages 0..7 (896 slots) are completely empty and dropped; only the final page (128 slots) remains.
    assert_eq!(arena.slot_capacity(), 128);
    assert_eq!(*arena.get(tail_live), 1023);
    assert!(arena.reclaim_work(false).is_none());
    // Re-allocating reuses interior page 0 with strictly higher generation than `interior_victim`.
    for i in 0..128 {
        let fresh = arena.insert(10_000 + i);
        assert!(arena.full_generation(fresh) > interior_victim_h.generation());
    }
    assert!(arena.try_get(interior_victim_h, Phase::Idle).is_none());
    assert_eq!(*arena.get(tail_live), 1023);
}

fn reused_arena_slot() -> (Arena<i32>, super::LocalHandle) {
    let mut arena = Arena::new(1);
    let stale = arena.insert(5);
    arena.begin_collection();
    arena.sweep(usize::MAX, |_| 0, |_, _| {});
    arena.end_sweep(0);
    let live = arena.insert(7);
    assert_eq!(stale.index(), live.index());
    assert_ne!(stale.gen16(), live.gen16());
    (arena, stale)
}

#[test]
fn generation_wraparound_at_65536_preserves_full_host_handle_and_local_access() {
    let mut arena = Arena::<i32>::new(7);
    let first = arena.insert(11);
    let first_h = arena.full_handle(first, 7);
    assert_eq!(first.gen16(), 1);
    assert_eq!(first_h.generation(), 1);

    // Advance slot generation to 65_535 while occupied, then sweep: slot must be quarantined
    // (not immediately reused on the next insert) until a subsequent full GC cycle completes.
    arena.slot_mut(first.index() as usize).generation = 65_535;
    let pre_wrap_local = LocalHandle::new(crate::value::TAG_TABLE, 65_535, first.index());
    let pre_wrap_h = arena.full_handle(pre_wrap_local, 7);
    assert_eq!(pre_wrap_h.generation(), 65_535);

    arena.begin_collection();
    arena.sweep(usize::MAX, |_| 0, |_, _| {});
    arena.release_quarantine();
    arena.end_sweep(0);
    assert_eq!(arena.try_get(first_h, Phase::Idle), None);
    assert_eq!(arena.try_get(pre_wrap_h, Phase::Idle), None);

    // Next insert cannot reuse the quarantined slot yet.
    let sibling = arena.insert(20);
    assert_ne!(
        sibling.index(),
        first.index(),
        "wrapping slot must stay quarantined until a full subsequent GC cycle completes"
    );
    // Aggressive page reclamation must also preserve the quarantined slot until released.
    arena.reclaim_empty_pages(true);

    // Run a subsequent full GC cycle keeping `sibling` alive: releases `first.index()` back to `free`.
    arena.begin_collection();
    arena.mark_black(sibling);
    arena.sweep(usize::MAX, |_| 0, |_, _| {});
    arena.release_quarantine();
    arena.end_sweep(0);

    // Slot returns to `free` without leaking and wraps cleanly to generation 65_536 (gen16 == 0).
    let wrapped = arena.insert(22);
    assert_eq!(wrapped.index(), first.index());
    assert_eq!(wrapped.gen16(), 0);
    assert_eq!(arena.full_generation(wrapped), 65_536);
    assert_eq!(*arena.get(wrapped), 22);
    let wrapped_h = arena.full_handle(wrapped, 7);
    assert_eq!(wrapped_h.generation(), 65_536);
    assert_eq!(arena.try_get(wrapped_h, Phase::Idle), Some(&22));
    assert_eq!(arena.try_get(first_h, Phase::Idle), None);
    assert_eq!(arena.try_get(pre_wrap_h, Phase::Idle), None);

    // One more free + reuse advances to generation 65_537 (gen16 == 1, matching `first.gen16()`):
    // old full host handle (`gen == 1`) must still be rejected.
    arena.begin_collection();
    arena.mark_black(sibling);
    arena.sweep(usize::MAX, |_| 0, |_, _| {});
    arena.release_quarantine();
    arena.end_sweep(0);
    let post_wrap = arena.insert(33);
    assert_eq!(post_wrap.index(), first.index());
    assert_eq!(post_wrap.gen16(), 1);
    assert_eq!(arena.full_generation(post_wrap), 65_537);
    assert_eq!(arena.try_get(first_h, Phase::Idle), None);
    assert_eq!(arena.try_get(pre_wrap_h, Phase::Idle), None);
    assert_eq!(arena.try_get(wrapped_h, Phase::Idle), None);
    assert_eq!(
        arena.try_get(arena.full_handle(post_wrap, 7), Phase::Idle),
        Some(&33)
    );
}

#[test]
fn quarantine_holds_wrapping_slots_across_paged_evict_and_reclaim_without_leaking() {
    let mut arena = Arena::<i32, 4>::new(9);
    // Grow into paged mode (> 32 slots for PAGE_SIZE = 4 -> FLAT_MAX = 32).
    let mut handles = Vec::new();
    for i in 0..40 {
        handles.push(arena.insert(i));
    }
    assert!(!arena.is_flat(), "expected paged arena");
    let target = handles[0];
    arena.slot_mut(target.index() as usize).generation = 65_535;
    let target_local = LocalHandle::new(crate::value::TAG_TABLE, 65_535, target.index());

    // Evict as condemned during sweeping: must enter quarantine instead of `free`.
    arena.begin_collection();
    for &h in &handles[1..] {
        arena.mark_black(h);
    }
    let evicted = arena.evict_condemned(target_local);
    assert_eq!(evicted, 0);
    arena.sweep(usize::MAX, |_| 0, |_, _| {});
    arena.release_quarantine();
    arena.end_sweep(0);

    // Slot 0 is quarantined: next insert must allocate a different slot, and reclaim must keep page 0.
    let other = arena.insert(99);
    assert_ne!(other.index(), target.index());
    arena.reclaim_empty_pages(true);

    // Subsequent full GC cycle releases slot 0 back to `free` without leaking.
    arena.begin_collection();
    for &h in &handles[1..] {
        arena.mark_black(h);
    }
    arena.mark_black(other);
    arena.sweep(usize::MAX, |_| 0, |_, _| {});
    arena.release_quarantine();
    arena.end_sweep(0);

    let reused = arena.insert(100);
    assert_eq!(reused.index(), target.index());
    assert_eq!(arena.full_generation(reused), 65_536);
    assert_eq!(*arena.get(reused), 100);
}

#[test]
fn quarantine_reclaim_scales_linearly_with_pages_and_preserves_pinned_pages() {
    // Compare 32 vs 128 paged arena pages (4x pages and 4x quarantined slots) with alternating
    // quarantined even pages and genuinely empty odd pages. Work must scale O(pages), never
    // O(pages * quarantined), and reclaim must drop only the empty odd pages until release.
    let run_paged = |num_pages: usize| -> u64 {
        const PAGE: usize = 128;
        let mut arena = Arena::<i32, PAGE>::new(11);
        arena.set_min_generation_for_test(65_534);
        // Push past FLAT_MAX (65_536) or explicitly transition into paged mode with `num_pages` pages.
        let total = num_pages * PAGE;
        let mut handles = Vec::with_capacity(total);
        for i in 0..total {
            handles.push(arena.insert(i as i32));
        }
        if arena.is_flat() {
            arena.force_paged_for_test();
        }
        assert!(!arena.is_flat(), "expected paged arena");
        // Keep odd pages at non-wrapping generation so they return to `free` (genuinely empty pages);
        // leave even pages at generation 65_535 so every slot on even pages enters quarantine.
        for &h in &handles {
            let page = (h.index() as usize) >> Arena::<i32, PAGE>::SHIFT;
            if page % 2 == 1 {
                arena.slot_mut(h.index() as usize).generation = 1;
            }
        }
        arena.begin_collection();
        arena.sweep(usize::MAX, |_| 0, |_, _| {});
        arena.release_quarantine();
        arena.end_sweep(0);

        let expected_empty = (num_pages / 2) * PAGE;
        super::take_quarantine_scan_steps();
        assert_eq!(arena.reclaimable_empty_slots(false), expected_empty);
        let units_reclaimable = super::take_quarantine_scan_steps();
        arena.reclaim_empty_pages(true);
        let units_reclaim = super::take_quarantine_scan_steps();

        // Only the odd empty pages were dropped; all even quarantined pages remain pinned.
        assert_eq!(arena.slot_capacity(), (num_pages / 2) * PAGE);
        assert_eq!(arena.reclaimable_empty_slots(false), 0);

        // Next full GC cycle releases all quarantined slots and allows reclaiming the rest cleanly.
        arena.begin_collection();
        arena.sweep(usize::MAX, |_| 0, |_, _| {});
        arena.release_quarantine();
        arena.end_sweep(0);
        arena.reclaim_empty_pages(true);
        assert_eq!(arena.slot_capacity(), 0);

        units_reclaimable + units_reclaim
    };

    let units_32 = run_paged(32);
    let units_128 = run_paged(128);
    // Strict O(pages) upper bound: 2 passes * num_pages (quadratic would be > 500_000 at 128 pages).
    assert!(
        units_32 <= 32 * 3,
        "32-page quarantine scan did {units_32} units (expected O(pages))"
    );
    assert!(
        units_128 <= 128 * 3,
        "128-page quarantine scan did {units_128} units (expected O(pages))"
    );
    assert!(
        units_128 <= units_32 * 5,
        "quarantine scan scaled superlinearly: 32p={units_32}, 128p={units_128}"
    );

    // Also verify flat-mode `flat_empty_page_stats` + `reclaim_empty_pages` (splits flat to paged
    // when interior empty pages exist while keeping quarantined pages pinned in O(pages) work).
    let mut flat = Arena::<i32, 128>::new(12);
    flat.set_min_generation_for_test(65_534);
    let mut fhandles = Vec::with_capacity(64 * 128);
    for i in 0..(64 * 128) {
        fhandles.push(flat.insert(i));
    }
    assert!(flat.is_flat(), "expected flat arena below FLAT_MAX");
    for &h in &fhandles {
        let page = (h.index() as usize) >> Arena::<i32, 128>::SHIFT;
        if page % 2 == 1 {
            flat.slot_mut(h.index() as usize).generation = 1;
        }
    }
    flat.begin_collection();
    flat.sweep(usize::MAX, |_| 0, |_, _| {});
    flat.release_quarantine();
    flat.end_sweep(0);
    super::take_quarantine_scan_steps();
    assert_eq!(flat.reclaimable_empty_slots(false), 32 * 128);
    let flat_units = super::take_quarantine_scan_steps();
    assert!(
        flat_units <= 64 * 2,
        "flat 64-page quarantine scan did {flat_units} units (expected O(pages))"
    );
    flat.reclaim_empty_pages(true);
    assert!(!flat.is_flat(), "interior empty pages transition to paged");
    assert_eq!(flat.slot_capacity(), 32 * 128);
}

#[test]
#[should_panic(expected = "a live internal handle")]
fn stale_internal_handle_cannot_read_a_reused_arena_slot() {
    let (arena, stale) = reused_arena_slot();
    arena.get(stale);
}

#[test]
#[should_panic(expected = "a live internal handle")]
fn stale_internal_handle_cannot_write_a_reused_arena_slot() {
    let (mut arena, stale) = reused_arena_slot();
    arena.get_mut(stale);
}

#[test]
fn inline_word_siphash_matches_generic_byte_siphash() {
    let hasher = super::KeyHasher::new([0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210]);
    for (tag, word) in [
        (1u8, 0u64),
        (1, 1.0_f64.to_bits()),
        (1, (-42.5_f64).to_bits()),
        (2, 1),
        (3, u64::MAX),
    ] {
        let mut buf = [0u8; 9];
        buf[0] = tag;
        buf[1..].copy_from_slice(&word.to_le_bytes());
        assert_eq!(hasher.word(tag, word), hasher.bytes(buf));
    }
}

#[test]
fn vm_hash_storage_writes_keep_the_numeric_hash_counter_connected() {
    let mut lua = crate::Lua::new(
        crate::Limits::DEFAULT,
        crate::Keys {
            hash: [193, 271],
            random: 0,
        },
    )
    .expect("state");
    let function = lua
        .load("hash", b"local t={} for i=1,1000 do t[-i]=i end")
        .expect("compile");
    NUMERIC_HASHES.with(|count| count.set(0));
    lua.call(function, &[]).expect("hash writes");
    // 1000 inserts + 4+8+16+32+64+128+256+512 = 1020 rehashes on compact 24-byte entries.
    assert_eq!(
        NUMERIC_HASHES.with(std::cell::Cell::get),
        2020,
        "a disconnected counter cannot make the no-hashing test pass vacuously"
    );
}

#[test]
fn arena_unswept_and_is_sweep_done_track_sweep_progress() {
    let mut arena = Arena::<i32>::new(1);
    assert!(arena.is_sweep_done());
    for i in 0..4 {
        arena.insert(i);
    }
    assert!(arena.is_sweep_done());
    assert_eq!(arena.unswept(), 0);

    arena.begin_collection();
    assert!(!arena.is_sweep_done());
    assert_eq!(arena.unswept(), 4);

    arena.sweep(2, |_| 8, |_, _| {});
    assert!(!arena.is_sweep_done());
    assert_eq!(arena.unswept(), 2);

    arena.sweep(2, |_| 8, |_, _| {});
    assert!(!arena.is_sweep_done());
    assert_eq!(arena.unswept(), 0);

    arena.end_sweep(8);
    assert!(arena.is_sweep_done());
}

#[test]
fn alloc_in_arena_and_record_swept_delta_track_sweeping_allocations() {
    let mut arena: Arena<usize> = Arena::new(1);
    let mut memory = 0usize;
    let mut gc_alloc = 0usize;
    let mut slack = 0usize;
    let ceiling = 1 << 20;
    let mut swept_delta = 0usize;
    let slot_bytes = 32usize;
    let object_bytes = 64usize;

    // 1) During Phase::Idle and Phase::Marking, alloc_in_arena must not touch swept_delta.
    for phase in [Phase::Idle, Phase::Marking] {
        let total = memory + arena.storage_bytes(slot_bytes);
        super::alloc_in_arena(
            &mut arena,
            &mut memory,
            &mut gc_alloc,
            &mut slack,
            total,
            ceiling,
            (phase, &mut swept_delta),
            (object_bytes, object_bytes, slot_bytes),
            || 1,
        )
        .expect("alloc in idle/marking");
        assert_eq!(swept_delta, 0);
    }

    // Add two more slots (total 4 slots: indices 0, 1, 2, 3), start collection, sweep slots 0 and 1.
    for _ in 0..2 {
        let total = memory + arena.storage_bytes(slot_bytes);
        super::alloc_in_arena(
            &mut arena,
            &mut memory,
            &mut gc_alloc,
            &mut slack,
            total,
            ceiling,
            (Phase::Idle, &mut swept_delta),
            (object_bytes, object_bytes, slot_bytes),
            || 1,
        )
        .expect("fill slots");
    }
    arena.begin_collection();
    arena.sweep(2, |_| object_bytes, |_, _| {});
    slack = arena.storage_bytes(slot_bytes);
    assert_eq!(arena.swept_cursor(), 2);

    // 2) Sweeping with recycled slot index < swept_cursor (free list has 0, 1): adds object_bytes.
    swept_delta = 0;
    let total = memory + arena.storage_bytes(slot_bytes);
    let recycled = super::alloc_in_arena(
        &mut arena,
        &mut memory,
        &mut gc_alloc,
        &mut slack,
        total,
        ceiling,
        (Phase::Sweeping, &mut swept_delta),
        (object_bytes, object_bytes, slot_bytes),
        || 2,
    )
    .expect("alloc recycled");
    assert!((recycled.index() as usize) < arena.swept_cursor());
    assert_eq!(swept_delta, object_bytes);

    // Drain the other free slot (0), then allocate at index 4 (> swept_cursor=2) and check index == swept_cursor.
    let total = memory + arena.storage_bytes(slot_bytes);
    let _ = super::alloc_in_arena(
        &mut arena,
        &mut memory,
        &mut gc_alloc,
        &mut slack,
        total,
        ceiling,
        (Phase::Sweeping, &mut swept_delta),
        (object_bytes, object_bytes, slot_bytes),
        || 3,
    )
    .expect("alloc second recycled");

    // 3) Sweeping at index > swept_cursor: sweep will visit it, so swept_delta stays unchanged.
    let before = swept_delta;
    let total = memory + arena.storage_bytes(slot_bytes);
    let pushed = super::alloc_in_arena(
        &mut arena,
        &mut memory,
        &mut gc_alloc,
        &mut slack,
        total,
        ceiling,
        (Phase::Sweeping, &mut swept_delta),
        (object_bytes, object_bytes, slot_bytes),
        || 4,
    )
    .expect("alloc past cursor");
    assert!((pushed.index() as usize) > arena.swept_cursor());
    assert_eq!(swept_delta, before);

    // Also test exact boundary index == swept_cursor (swept_cursor == 0 on fresh collection after appending at 0).
    let mut fresh: Arena<usize> = Arena::new(1);
    let mut fresh_slack = 0usize;
    fresh.begin_collection();
    assert_eq!(fresh.swept_cursor(), 0);
    swept_delta = 0;
    let total = memory + fresh.storage_bytes(slot_bytes);
    let at_cursor = super::alloc_in_arena(
        &mut fresh,
        &mut memory,
        &mut gc_alloc,
        &mut fresh_slack,
        total,
        ceiling,
        (Phase::Sweeping, &mut swept_delta),
        (object_bytes, object_bytes, slot_bytes),
        || 5,
    )
    .expect("alloc at exact cursor");
    assert_eq!(at_cursor.index() as usize, fresh.swept_cursor());
    assert_eq!(swept_delta, 0);

    // 4) Sweeping after arena.end_sweep() (is_sweep_done() == true): adds reserve_bytes (exact, no double-count).
    arena.sweep(usize::MAX, |_| object_bytes, |_, _| {});
    arena.end_sweep(slot_bytes);
    slack = arena.storage_bytes(slot_bytes);
    assert!(arena.is_sweep_done());
    swept_delta = 0;
    let mem_before = memory;
    let total = memory + arena.storage_bytes(slot_bytes);
    super::alloc_in_arena(
        &mut arena,
        &mut memory,
        &mut gc_alloc,
        &mut slack,
        total,
        ceiling,
        (Phase::Sweeping, &mut swept_delta),
        (object_bytes, object_bytes, slot_bytes),
        || 6,
    )
    .expect("alloc after sweep done");
    let charged = memory - mem_before;
    assert_eq!(swept_delta, charged);

    // 5) Heap::record_swept_delta records only during Phase::Sweeping.
    let mut heap = super::Heap::new(1 << 20, [1, 2], 1);
    heap.phase = Phase::Idle;
    heap.record_swept_delta(128);
    assert_eq!(heap.swept_delta, 0);
    heap.phase = Phase::Marking;
    heap.record_swept_delta(128);
    assert_eq!(heap.swept_delta, 0);
    heap.phase = Phase::Sweeping;
    heap.record_swept_delta(128);
    assert_eq!(heap.swept_delta, 128);
}

#[test]
fn alloc_in_arena_and_record_swept_delta_for_table_clones() {
    let mut heap = Heap::new(1 << 20, [1, 2], 1);
    heap.fuel.left = 1_000;
    let source = heap.new_table(0, 0).expect("source");
    let dead = heap.new_table(0, 0).expect("slot to recycle");
    let retained = heap.new_table(0, 0).expect("slot to keep past the cursor");
    heap.tables.begin_collection();
    heap.tables.keep(source);
    heap.tables.keep(retained);
    heap.phase = Phase::Sweeping;
    heap.tables.sweep(2, |table| table.bytes(), |_, _| {});
    heap.refresh_arena_slack();

    let recycled = heap
        .clone_table(source, 0, 0)
        .expect("clone into swept slot");
    assert_eq!(recycled.index(), dead.index());
    assert!((recycled.index() as usize) < heap.tables.swept_cursor());
    assert_eq!(heap.swept_delta, TABLE_SIZE);

    heap.tables.sweep(1, |table| table.bytes(), |_, _| {});
    heap.refresh_arena_slack();
    let cursor = heap.tables.swept_cursor();
    let at_cursor = heap.clone_table(source, 0, 0).expect("clone at cursor");
    assert_eq!(at_cursor.index() as usize, cursor);
    assert_eq!(heap.swept_delta, TABLE_SIZE);

    heap.tables.sweep(1, |table| table.bytes(), |_, _| {});
    heap.refresh_arena_slack();
    assert!(heap.tables.is_swept());
    heap.tables.end_sweep(TABLE_SIZE);
    let cap_before = heap.tables.slot_capacity();
    let memory_before = heap.memory;
    let delta_before = heap.swept_delta;
    heap.clone_table(source, 0, 0)
        .expect("clone after table sweep completes");
    assert!(
        heap.tables.slot_capacity() > cap_before,
        "this clone grows the arena"
    );
    let charged = heap.memory - memory_before;
    assert_eq!(charged, TABLE_SIZE);
    assert_eq!(heap.swept_delta - delta_before, charged);
}

#[test]
fn heap_charge_and_add_transient_enforce_exact_ceiling_boundaries() {
    let mut heap = super::Heap::new(1024, [1, 2], 1);
    let ceiling = heap.ceiling();
    assert_eq!(ceiling, 1024 + 256);

    // Heap::charge: exact ceiling succeeds, +1 and +128 fail with Limit::Memory.
    assert!(heap.charge(ceiling).is_ok());
    assert_eq!(heap.memory, ceiling);
    assert!(matches!(
        heap.charge(1),
        Err(crate::LuaError::Limit(crate::Limit::Memory))
    ));
    assert!(matches!(
        heap.charge(128),
        Err(crate::LuaError::Limit(crate::Limit::Memory))
    ));

    // Reset memory below ceiling and test overshoot by >1 in one call.
    heap.memory = ceiling - 10;
    assert!(matches!(
        heap.charge(50),
        Err(crate::LuaError::Limit(crate::Limit::Memory))
    ));
    assert_eq!(heap.memory, ceiling - 10);

    // Heap::add_transient: exact room succeeds, +1 fails with Limit::Memory.
    assert!(heap.add_transient(10).is_ok());
    assert_eq!(heap.transient, 10);
    assert!(matches!(
        heap.add_transient(1),
        Err(crate::LuaError::Limit(crate::Limit::Memory))
    ));
    heap.release_transient(10);
    assert_eq!(heap.transient, 0);
}

#[test]
fn staged_and_pending_finalizer_storage_is_charged_once_per_growth() {
    let mut heap = Heap::new(1 << 20, [1, 2], 1);
    let baseline = heap.memory;
    let mut pending_bytes = 0;
    let mut staged_bytes = 0;
    for index in 0..20 {
        let id = LocalHandle::new(crate::value::TAG_USERDATA, 1, index);
        heap.finalizers.push_back(id);
        heap.staged_finalizers.push(id);

        let pending_capacity = heap.finalizers.items.capacity() * LOCAL_HANDLE_BYTES;
        let staged_capacity = heap.staged_finalizers.items.capacity() * LOCAL_HANDLE_BYTES;
        assert_eq!(heap.finalizers.bytes(), pending_capacity);
        assert_eq!(heap.staged_finalizers.bytes(), staged_capacity);
        assert_eq!(heap.finalizers.grown, pending_capacity - pending_bytes);
        assert_eq!(heap.staged_finalizers.grown, staged_capacity - staged_bytes);
        heap.count_gray();
        assert_eq!(heap.memory, baseline + pending_capacity + staged_capacity);
        heap.count_gray();
        assert_eq!(heap.memory, baseline + pending_capacity + staged_capacity);
        pending_bytes = pending_capacity;
        staged_bytes = staged_capacity;
    }

    for index in 0..20 {
        assert_eq!(
            heap.finalizers.pop_front(),
            Some(LocalHandle::new(crate::value::TAG_USERDATA, 1, index))
        );
    }
    assert_eq!(heap.finalizers.release_bytes(), pending_bytes);
    heap.staged_finalizers.clear();
    assert_eq!(heap.staged_finalizers.len(), 0);
    assert_eq!(heap.staged_finalizers.bytes(), staged_bytes);
    heap.staged_finalizers.release();
    assert_eq!(heap.finalizers.bytes(), 0);
    assert_eq!(heap.staged_finalizers.bytes(), 0);
}

#[test]
fn userdata_sweep_reuses_the_penultimate_generation_and_retires_the_last() {
    let mut heap = Heap::new(1 << 20, [1, 2], 1);
    heap.userdata.min_generation = u32::MAX - 2;
    let first = heap.new_userdata(Box::new(()), None).expect("userdata");
    assert_eq!(heap.userdata.full_generation(first), u32::MAX - 1);
    heap.userdata.begin_collection();
    assert_eq!(heap.sweep_userdata(1), (0, 1, 1));
    heap.userdata.end_sweep(super::USERDATA_SIZE);

    let last = heap.new_userdata(Box::new(()), None).expect("slot reuse");
    assert_eq!(last.index(), first.index());
    assert_eq!(heap.userdata.full_generation(last), u32::MAX);
    heap.userdata.begin_collection();
    assert_eq!(heap.sweep_userdata(1), (0, 1, 1));
    heap.userdata.end_sweep(super::USERDATA_SIZE);

    let next = heap
        .new_userdata(Box::new(()), None)
        .expect("different slot after retiring the old generation");
    assert_ne!(next.index(), last.index());
    assert_eq!(heap.udata_head, Some(next.index()));
    assert_eq!(heap.userdata_next(next.index()), None);
}

#[test]
fn close_queue_orders_userdata_across_four_billion_allocations() {
    let mut heap = Heap::new(1 << 20, [1, 2], 1);
    heap.udata_seq = u32::MAX - 1;
    let older = heap.new_userdata(Box::new(()), None).unwrap();
    let fuel = heap.fuel.left;
    heap.fuel.left = 0;
    assert!(matches!(
        heap.new_userdata(Box::new(()), None),
        Err(crate::LuaError::Limit(Limit::FuelPerCall))
    ));
    heap.fuel.left = fuel;
    let cap = heap.cap;
    heap.cap = 0;
    assert!(matches!(
        heap.new_userdata(Box::new(()), None),
        Err(crate::LuaError::Limit(Limit::Memory))
    ));
    assert_eq!(heap.udata_seq, u32::MAX);
    assert_eq!(heap.transient, 0);
    heap.cap = cap;
    let newer = heap.new_userdata(Box::new(()), None).unwrap();
    heap.finalizers.push_back(older);
    heap.finalizers.push_back(newer);
    heap.finalizers.sort_by_reverse_creation(&heap.userdata);
    assert_eq!(heap.finalizers.get(0), Some(newer));
    assert_eq!(heap.finalizers.get(1), Some(older));
}

#[test]
fn charge_rejects_overflowing_memory_reservation() {
    let mut heap = Heap::new(usize::MAX, [1, 2], 1);
    heap.charge(64).expect("initial charge fits");
    let before = heap.memory;
    assert!(matches!(
        heap.charge(usize::MAX),
        Err(crate::LuaError::Limit(Limit::Memory))
    ));
    assert_eq!(heap.memory, before);
}

#[test]
fn reclaim_empty_pages_guards_active_sweep_cycle() {
    let mut arena: Arena<usize> = Arena::new(1);
    let mut handles = Vec::new();
    for i in 0..300 {
        handles.push(arena.insert(i));
    }
    let keep_tail = *handles.last().unwrap();
    arena.begin_collection();
    arena.keep(keep_tail);
    // Partial sweep frees page 0 while page 1+ still have unswept slots.
    let (_, walked, freed) = arena.sweep(128, |_| 8, |_, _| {});
    assert_eq!(walked, 128);
    assert_eq!(freed, 128);
    assert!(arena.unswept() > 0, "sweep cycle is still open");
    assert_eq!(
        arena.reclaimable_empty_slots(false),
        0,
        "must report zero reclaimable slots while unswept_slots > 0"
    );
    assert_eq!(
        arena.reclaim_work(true),
        None,
        "must report no reclaim work while unswept_slots > 0"
    );

    // Once the sweep finishes, empty pages become reclaimable again.
    arena.sweep(usize::MAX, |_| 8, |_, _| {});
    arena.finish_sweep();
    assert_eq!(arena.unswept(), 0);
    assert!(arena.reclaimable_empty_slots(false) >= 128);
    arena.reclaim_empty_pages(true);
    assert!(arena.slot_capacity() < 300);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "cannot drop arena pages while sweep slots remain")]
fn reclaim_empty_pages_debug_asserts_during_open_sweep() {
    let mut arena: Arena<usize> = Arena::new(1);
    for i in 0..300 {
        arena.insert(i);
    }
    arena.begin_collection();
    arena.sweep(128, |_| 8, |_, _| {});
    assert!(arena.unswept() > 0);
    arena.reclaim_empty_pages(true);
}

#[cfg(target_arch = "wasm32")]
#[test]
fn userdata_slot_preserves_wasm_layout() {
    assert_eq!(std::mem::size_of::<super::Slot<super::Userdata>>(), 48);
}
