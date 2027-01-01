//! The collector: pieces of a large object with the script mutating the object between two pieces, and collections
//! stopped by fuel anywhere and resumed by the next call.

use super::Phase;
use crate::heap::{Function, Partial};
use crate::value::SlotVal;
use crate::{Error, GcStress, Keys, Limit, Limits, Lua, Value};

#[test]
fn failing_to_copy_yielded_values_reports_pending_reads_and_refunds_the_stack() {
    use std::sync::{Arc, Mutex};

    for stress in [GcStress::Off, GcStress::Full, GcStress::Incremental] {
        // Case 1: direct host resume where `copy_values` fails at the memory ceiling while
        // a `StringGsub` continuation holds both `cont_extra > 0` and a pending missing read.
        let mut lua = fresh_gc_lua();
        lua.set_gc_stress(stress);
        let accounting = Arc::new(Mutex::new(None));
        let capture = Arc::clone(&accounting);
        let yield_at_ceiling = lua
            .function(
                "yield_at_ceiling",
                Arc::new(move |vm, _| {
                    let produced = vm.yield_results(&[Value::Number(1.0)])?;
                    assert!(
                        vm.cont_extra > 0,
                        "substitution has charged continuation storage"
                    );
                    vm.gc_collect_without_finalizers()?;
                    let memory = vm.memory();
                    let reservation = vm.heap.room_to_ceiling();
                    vm.heap.add_transient(reservation)?;
                    *capture.lock().unwrap() = Some((reservation, memory, vm.stack_charged));
                    Ok(produced)
                }),
            )
            .unwrap();
        lua.set_global("yield_at_ceiling", yield_at_ceiling)
            .unwrap();
        let values = lua
            .exec(
                "yield_copy_limit",
                br#"
                local replacement = setmetatable({first = 'replacement'}, {__index = function()
                    return (yield_at_ceiling())
                end})
                return function() return string.gsub('first second', '%a+', replacement) end,
                    replacement
                "#,
            )
            .unwrap();
        let Value::Table(watched) = values[1] else {
            panic!("expected the replacement table");
        };
        let thread = lua.create_thread(values[0]).unwrap();
        lua.pin(Value::Thread(thread)).unwrap();
        let reads = Arc::new(Mutex::new(Vec::new()));
        let capture = Arc::clone(&reads);
        lua.vm()
            .observe_missing_reads(
                &[watched],
                Some(Arc::new(move |table, key| {
                    capture.lock().unwrap().push((table, key.to_vec()));
                })),
            )
            .unwrap();

        lua.collect().unwrap();
        let (outcome, _) = lua.resume_thread(thread, None, &[]);
        let (reservation, memory, stack_charged) = accounting.lock().unwrap().unwrap();
        let vm = lua.vm();
        vm.heap.release_transient(reservation);
        assert!(
            matches!(outcome, Err(Error::Limit(Limit::Memory))),
            "{stress:?}"
        );
        assert_eq!(vm.memory(), memory - stack_charged, "{stress:?}");
        let dead = vm.heap.threads.get(thread.to_local());
        assert_eq!((dead.charged, dead.cont_extra), (0, 0));
        assert!(dead.conts.is_empty() && dead.pending.is_none());
        assert_eq!(
            vm.thread_status(thread),
            Some(crate::ThreadStatusKind::Error)
        );

        lua.collect().unwrap();
        assert_eq!(
            *reads.lock().unwrap(),
            [(watched, b"second".to_vec())],
            "{stress:?}"
        );

        // Case 2: nested `coroutine.resume` from an outer watched `__index` lookup must report
        // the dying child's pending read and then the outer resumer's read, each exactly once.
        let mut lua = fresh_gc_lua();
        lua.set_gc_stress(stress);
        let reserved = Arc::new(Mutex::new(None));
        let capture = Arc::clone(&reserved);
        let yield_at_ceiling = lua
            .function(
                "yield_at_ceiling",
                Arc::new(move |vm, _| {
                    let produced = vm.yield_results(&[Value::Number(1.0)])?;
                    vm.gc_collect_without_finalizers()?;
                    let reservation = vm.heap.room_to_ceiling();
                    vm.heap.add_transient(reservation)?;
                    *capture.lock().unwrap() = Some(reservation);
                    Ok(produced)
                }),
            )
            .unwrap();
        lua.set_global("yield_at_ceiling", yield_at_ceiling)
            .unwrap();
        let values = lua
            .exec(
                "nested_yield_copy_limit",
                br#"
                local replacement = setmetatable({first = 'replacement'}, {__index = function()
                    return (yield_at_ceiling())
                end})
                local child = coroutine.create(function()
                    return string.gsub('first second', '%a+', replacement)
                end)
                setmetatable(_G, {__index = function()
                    return coroutine.resume(child)
                end})
                return function() return ParentMissing end, replacement, child
                "#,
            )
            .unwrap();
        let Value::Table(watched) = values[1] else {
            panic!("expected the replacement table");
        };
        let Value::Thread(child) = values[2] else {
            panic!("expected the child coroutine");
        };
        lua.pin(values[0]).unwrap();
        lua.pin(Value::Thread(child)).unwrap();
        let globals = lua.globals();
        let nested_reads = Arc::new(Mutex::new(Vec::new()));
        let capture = Arc::clone(&nested_reads);
        lua.vm()
            .observe_missing_reads(
                &[globals, watched],
                Some(Arc::new(move |table, key| {
                    capture.lock().unwrap().push((table, key.to_vec()));
                })),
            )
            .unwrap();

        let outcome = lua.call(values[0], &[]);
        let reservation = reserved.lock().unwrap().unwrap();
        let vm = lua.vm();
        vm.heap.release_transient(reservation);
        assert!(
            matches!(outcome, Err(Error::Limit(Limit::Memory))),
            "nested {stress:?}"
        );
        let dead = vm.heap.threads.get(child.to_local());
        assert_eq!((dead.charged, dead.cont_extra), (0, 0));
        assert!(dead.conts.is_empty() && dead.pending.is_none());
        assert_eq!(
            vm.thread_status(child),
            Some(crate::ThreadStatusKind::Error)
        );
        lua.collect().unwrap();
        assert_eq!(
            *nested_reads.lock().unwrap(),
            [
                (watched, b"second".to_vec()),
                (globals, b"ParentMissing".to_vec()),
            ],
            "nested {stress:?}"
        );
    }
}

#[test]
fn gc_charges_for_the_pending_gsub_lookup_key() {
    use std::sync::Arc;

    let mut lua = fresh_gc_lua();
    let probe = lua
        .function(
            "probe",
            Arc::new(|vm, _| {
                vm.collect()?;
                assert_eq!(vm.conts.len(), 1);
                let roots_without_key = vm.stack.len()
                    + vm.pinned.len()
                    + vm.temp_roots.len()
                    + vm.root_slots.len()
                    + vm.heap.finalizers.len()
                    + 2 * vm.frames.len()
                    + 3
                    + vm.names.all().len()
                    + 5;
                let per_fuel = super::GC_OBJECTS_PER_FUEL;
                let pad = roots_without_key.next_multiple_of(per_fuel) - roots_without_key;
                let original_roots = vm.temp_roots.len();
                vm.temp_roots.resize(original_roots + pad, SlotVal::NIL);
                let before = vm.heap.fuel.left;
                vm.gc_start()?;
                let spent = before - vm.heap.fuel.left;
                vm.temp_roots.truncate(original_roots);
                assert_eq!(
                    spent as usize,
                    (roots_without_key + pad + 1).div_ceil(per_fuel)
                );
                Ok(0)
            }),
        )
        .unwrap();
    lua.set_global("probe", probe).unwrap();
    lua.exec(
        "=gsub_roots",
        br#"local t = setmetatable({}, {__index = function() probe() end})
            assert(string.gsub("a", "%a", t) == "a")"#,
    )
    .unwrap();
}

#[test]
fn sweeping_counts_the_charged_storage_of_running_and_suspended_continuations() {
    use std::sync::Arc;

    let mut lua = fresh_gc_lua();
    let probe = lua
        .function(
            "probe",
            Arc::new(|vm, args| {
                let Value::Thread(suspended) = vm.check_any(args, 0)? else {
                    panic!("expected the suspended coroutine");
                };
                let thread = vm.heap.threads.get(suspended.to_local());
                let charged = [vm.stack_charged, thread.charged];
                let running = vm.current.index() as usize;
                assert_eq!(suspended.to_local().index() as usize, running + 1);
                vm.gc_complete()?;
                vm.gc_start()?;
                vm.gc_advance(usize::MAX)?;
                for _ in 0..1024 {
                    if vm.gc_arena == super::SweepArena::Threads {
                        break;
                    }
                    vm.gc_advance(1)?;
                }
                assert_eq!(vm.gc_arena, super::SweepArena::Threads);
                assert_eq!(vm.heap.threads.swept_cursor(), running);
                for bytes in charged {
                    let kept = vm.gc_kept;
                    vm.gc_advance(1)?;
                    assert_eq!(vm.gc_kept - kept, super::THREAD_BYTES + bytes);
                }

                // Extra bytes allocated after this thread was swept belong to swept_delta.
                let before = (vm.memory(), vm.gc_kept, vm.heap.swept_delta);
                vm.charge_cont_extra(32)?;
                assert_eq!(vm.memory(), before.0 + 32);
                assert_eq!(vm.heap.swept_delta, before.2 + 32);
                vm.refund_cont_extra(32);
                assert_eq!((vm.memory(), vm.gc_kept, vm.heap.swept_delta), before);
                vm.gc_complete()?;
                Ok(0)
            }),
        )
        .unwrap();
    lua.set_global("probe", probe).unwrap();
    lua.exec(
        "=continuation_sweep",
        br#"
        local replacement = string.rep("z", 40)
        local function substitute(replace)
            return pcall(pcall, pcall, pcall, pcall, pcall, string.gsub, "xy", ".", replace)
        end
        local function check(a, b, c, d, e, f, text, count)
            assert(a and b and c and d and e and f and text == replacement .. replacement and count == 2)
        end
        local suspended = coroutine.create(function()
            return substitute(function(ch)
                if ch == "y" then coroutine.yield() end
                return replacement
            end)
        end)
        local later = coroutine.create(function() end)
        assert(coroutine.resume(suspended))
        check(substitute(function(ch)
            if ch == "y" then probe(suspended, later) end
            return replacement
        end))
        local function finish(ok, ...)
            assert(ok)
            check(...)
        end
        finish(coroutine.resume(suspended))
        "#,
    )
    .unwrap();
}

#[test]
fn resumed_gsub_buffers_charge_capacity_and_use_exact_room_when_growth_would_not_fit() {
    use std::sync::Arc;

    // (replacement length, capacity before the append, remaining memory room)
    let growth = [
        (16, 0, None),
        (16, 32, None),
        (1, 32, Some(32)),
        (31, 64, None),
        (16, 64, None),
        (0, 80, None),
    ];
    let fallback = [
        (32, 0, None),
        (1, 32, Some(1)),
        (1, 33, Some(2)),
        (0, 34, None),
    ];
    for steps in [growth.as_slice(), fallback.as_slice()] {
        let mut lua = fresh_gc_lua();
        lua.set_limits(lua.limits().with_string_length(80)).unwrap();
        let gsub = lua.exec("lookup", b"return string.gsub").unwrap()[0];
        let source = lua.string(&vec![b'a'; steps.len()]).unwrap();
        let pattern = lua.string(b"()a").unwrap();
        let replacements: Vec<_> = steps
            .iter()
            .map(|&(len, _, _)| lua.string(&vec![b'z'; len]).unwrap())
            .collect();
        let expected_len: usize = steps.iter().map(|&(len, _, _)| len).sum();
        let plan = steps.to_vec();
        let replace = lua
            .function(
                "replace",
                Arc::new(move |vm, args| {
                    let Value::Number(position) = vm.check_any(args, 0)? else {
                        panic!("expected a pattern position");
                    };
                    let index = position as usize - 1;
                    vm.heap.release_transient(vm.heap.transient);
                    let Some(super::cont::ContKind::StringGsub(state)) =
                        vm.conts.last().map(|cont| &cont.kind)
                    else {
                        panic!("expected a suspended substitution");
                    };
                    let (_, capacity, room) = plan[index];
                    assert_eq!(state.out.capacity(), capacity, "append {position}");
                    assert_eq!(state.out_charged, capacity, "append {position}");
                    let produced = vm.results(&[replacements[index]])?;
                    if let Some(room) = room {
                        vm.heap.add_transient(vm.heap.room_to_ceiling() - room)?;
                    }
                    Ok(produced)
                }),
            )
            .unwrap();
        let result = lua.call(gsub, &[source, pattern, replace]).unwrap();
        assert_eq!(result[1], Value::Number(steps.len() as f64));
        assert_eq!(
            lua.string_bytes_arc(result[0]).unwrap().as_ref(),
            vec![b'z'; expected_len]
        );
    }
}

#[test]
fn changing_the_string_limit_keeps_gsub_buffer_capacity_when_the_append_fits() {
    use std::sync::Arc;

    for second in [b"ssss".as_slice(), b"ssssssss"] {
        let mut lua = fresh_gc_lua();
        lua.set_limits(lua.limits().with_string_length(16)).unwrap();
        let source = lua.string(b"aaa").unwrap();
        let pattern = lua.string(b"()a").unwrap();
        let first = lua.string(b"ffffffff").unwrap();
        let second = lua.string(second).unwrap();
        let gsub = lua.exec("lookup", b"return string.gsub").unwrap()[0];
        let replace = lua
            .function(
                "replace",
                Arc::new(move |vm, args| match vm.check_integer(args, 0)? {
                    1 => vm.results(&[first]),
                    2 => {
                        vm.set_limits(vm.limits.with_string_length(80))?;
                        vm.results(&[second])
                    }
                    3 => {
                        let Some(super::cont::ContKind::StringGsub(state)) =
                            vm.conts.last().map(|cont| &cont.kind)
                        else {
                            panic!("expected a suspended substitution");
                        };
                        assert_eq!(state.out.capacity(), 16);
                        assert_eq!(state.out_charged, 16);
                        Ok(0)
                    }
                    _ => panic!("unexpected match"),
                }),
            )
            .unwrap();
        let results = lua.call(gsub, &[source, pattern, replace]).unwrap();
        assert_eq!(results[1], Value::Number(3.0));
        let expected = [
            b"ffffffff".as_slice(),
            &lua.string_bytes_arc(second).unwrap(),
            b"a",
        ]
        .concat();
        assert_eq!(lua.string_bytes_arc(results[0]).unwrap().as_ref(), expected);
    }
}

#[test]
fn gsub_plain_table_replacements_fit_with_room_for_only_synchronous_scratch() {
    let mut lua = fresh_gc_lua();
    let inputs = lua
        .exec("lookup", b"return string.gsub, 'a', 'a', {a = 'x'}, 'x'")
        .unwrap();
    let vm = lua.vm();
    vm.reserve_stack(32).unwrap();
    vm.root_guard().push_root(SlotVal::NIL).unwrap();
    let reserved = vm.heap.room_to_ceiling() - 48;
    vm.heap.add_transient(reserved).unwrap();
    let result = lua.call(inputs[0], &inputs[1..4]);
    lua.vm().heap.release_transient(reserved);
    assert_eq!(result.unwrap(), [inputs[4], Value::Number(1.0)]);
}

#[test]
fn staging_foreach_callbacks_charges_stack_growth_at_its_capacity_boundary() {
    use std::sync::Arc;

    let mut lua = fresh_gc_lua();
    let input = lua
        .exec("staging", b"return table.foreach, {key = 41}")
        .unwrap();
    let (foreach, table) = (input[0], input[1]);
    let visitor = lua
        .function(
            "visitor",
            Arc::new(|vm, args| {
                assert_eq!(vm.check_any(args, 1)?, Value::Number(41.0));
                Ok(0)
            }),
        )
        .unwrap();
    let run = lua
        .function(
            "run",
            Arc::new(move |vm, _| {
                vm.reserve_stack(32.max(vm.stack.len() + 8))?;
                let initial = vm.stack.capacity();
                for (room, capacity) in [(4, initial), (3, 2 * initial)] {
                    vm.set_stack(initial - room)?;
                    let before = vm.stack_charged;
                    let cont_capacity = vm.conts.capacity();
                    assert!(vm.call(foreach, &[table, visitor])?.is_empty());
                    assert_eq!(vm.stack.capacity(), capacity);
                    assert_eq!(
                        vm.stack_charged - before,
                        (capacity - initial) * crate::value::SLOT_BYTES
                            + (vm.conts.capacity() - cont_capacity) * super::CONT_BYTES
                    );
                }
                Ok(0)
            }),
        )
        .unwrap();
    lua.call(run, &[]).unwrap();
    lua.set_global("stage", run).unwrap();
    assert_eq!(
        lua.exec(
            "stage_above_frames",
            br#"
            local function inner(a, b, c, d, e, f, g, h)
                stage()
                return a + b + c + d + e + f + g + h
            end
            local function outer(a, b, c, d, e, f, g, h)
                return (inner(a, b, c, d, e, f, g, h))
            end
            return outer(1, 2, 3, 4, 5, 6, 7, 8)
            "#,
        )
        .unwrap(),
        [Value::Number(36.0)]
    );
}

#[test]
fn resumable_callbacks_reserve_their_scratch_slots_without_surplus_growth() {
    use std::sync::Arc;

    let mut lua = fresh_gc_lua();
    let empty = lua
        .function("zero_results", Arc::new(|_, _| Ok(0)))
        .unwrap();
    lua.set_global("zero_results", empty).unwrap();
    let inputs = lua
        .exec(
            "scratch_arguments",
            br#"
            local empty = zero_results
            local sample = setmetatable({}, {__tostring = empty})
            local mt = {__lt = empty}
            return tostring, sample, table.sort, {1, 2},
                {setmetatable({}, mt), setmetatable({}, mt)}, string.gsub, "abc", "(.)(.)(.)"
            "#,
        )
        .unwrap();
    let run = lua
        .function(
            "scratch_boundaries",
            Arc::new(move |vm, _| {
                vm.reserve_stack(32)?;
                let capacity = vm.stack.capacity();
                for (function, args, slots) in [
                    (inputs[0], vec![inputs[1]], 2),
                    (inputs[2], vec![inputs[3], empty], 7),
                    (inputs[2], vec![inputs[4]], 7),
                    (inputs[5], vec![inputs[6], inputs[7], empty], 5),
                ] {
                    vm.set_stack(capacity - slots)?;
                    vm.call(function, &args)?;
                    assert_eq!(
                        vm.stack.capacity(),
                        capacity,
                        "needed {slots} scratch slots"
                    );
                }
                vm.set_stack(capacity - 4)?;
                let charged = vm.stack_charged;
                let cont_capacity = vm.conts.capacity();
                assert_eq!(
                    vm.call(inputs[5], &[inputs[6], inputs[7], empty])?,
                    [inputs[6], Value::Number(1.0)]
                );
                assert_eq!(vm.conts.capacity(), cont_capacity);
                assert_eq!(vm.stack.capacity(), 2 * capacity);
                assert_eq!(
                    vm.stack_charged - charged,
                    capacity * crate::value::SLOT_BYTES
                );
                Ok(0)
            }),
        )
        .unwrap();
    lua.call(run, &[]).unwrap();
}

#[test]
fn suspended_gsub_table_lookup_pays_for_tracing_its_continuation() {
    let mut lua = fresh_gc_lua();
    let values = lua
        .exec(
            "trace_suspended_lookup",
            br#"
            local thread = coroutine.create(string.gsub)
            local replacement = setmetatable({}, {__index = coroutine.yield})
            local ok, receiver, key = coroutine.resume(thread, "a", ".", replacement)
            assert(ok and receiver == replacement and key == "a")
            return thread
            "#,
        )
        .unwrap();
    let Value::Thread(thread) = values[0] else {
        panic!("expected the suspended coroutine");
    };
    let vm = lua.vm();
    vm.gc_start().unwrap();
    assert!(vm.heap.gray_value(SlotVal::thread(thread.to_local())));
    let before = vm.fuel_left();
    assert!(!vm.trace_gray(1).unwrap());
    // Trace the thread and its pending substitution key before scanning its stack.
    assert_eq!(before - vm.fuel_left(), 1);
    vm.gc_complete().unwrap();
    let replacement = lua.string(b"b").unwrap();
    let (outcome, _) = lua.resume_thread(thread, None, &[replacement]);
    assert!(matches!(
        outcome.unwrap(),
        crate::ResumeOutcome::Returned(values) if values == [replacement, Value::Number(1.0)]
    ));
}

#[test]
fn writing_an_existing_finalizer_keeps_incremental_separation_progress() {
    let mut lua = fresh_gc_lua();
    let writer = lua
        .exec(
            "finalizer_writes",
            br#"
            local anchor = newproxy(true)
            local metatable = getmetatable(anchor)
            local finalize = function() end
            metatable.__gc = finalize
            for _ = 1, 64 do newproxy(anchor) end
            return function() metatable.__gc = finalize end
            "#,
        )
        .unwrap()[0];
    lua.pin(writer).unwrap();
    lua.call(writer, &[]).unwrap();
    let vm = lua.vm();
    vm.gc_start().unwrap();
    assert!(vm.trace_gray(usize::MAX).unwrap());
    let mut budget = 1;
    loop {
        vm.heap.fuel.left = budget;
        assert!(matches!(
            vm.gc_advance(usize::MAX),
            Err(crate::LuaError::Limit(Limit::FuelPerCall))
        ));
        if !vm.heap.staged_finalizers.is_empty() {
            break;
        }
        budget += 1;
        assert!(
            budget <= 256,
            "the collector never reached finalizer separation"
        );
    }
    let staged = vm.heap.staged_finalizers.len();
    assert!(matches!(
        vm.gc_atomic_stage,
        super::AtomicStage::SeparateFinalizers { .. }
    ));

    // Execute only the writer between two explicitly fueled collector slices.
    vm.gc_threshold = usize::MAX;
    lua.call(writer, &[]).unwrap();
    let vm = lua.vm();
    vm.heap.fuel.left = budget;
    assert!(matches!(
        vm.gc_advance(usize::MAX),
        Err(crate::LuaError::Limit(Limit::FuelPerCall))
    ));
    assert!(vm.heap.staged_finalizers.len() > staged);
    vm.heap.fuel.left = AMPLE;
    vm.gc_complete().unwrap();
}

#[test]
fn a_new_lua_frame_requires_memory_even_when_value_slots_are_already_reserved() {
    let mut lua = fresh_gc_lua();
    let function = lua.load("frame_memory", b"return 47").unwrap();
    let vm = lua.vm();
    vm.reserve_stack(32).unwrap();
    let available = vm.heap.room_to_ceiling();
    vm.heap.add_transient(available).unwrap();
    let failure = lua.call(function, &[]);
    lua.vm().heap.release_transient(available);
    assert!(matches!(failure, Err(Error::Limit(Limit::Memory))));
    assert_eq!(lua.call(function, &[]).unwrap(), [Value::Number(47.0)]);
}

#[test]
fn nested_protected_calls_pay_for_the_capacity_their_continuations_use() {
    use std::sync::Arc;

    let mut lua = fresh_gc_lua();
    let probe = lua
        .function(
            "probe",
            Arc::new(|vm, _| {
                assert_eq!(vm.conts.len(), 6);
                assert_eq!(vm.conts.capacity(), 8);
                vm.results(&[Value::Number(47.0)])
            }),
        )
        .unwrap();
    lua.set_global("probe", probe).unwrap();
    let values = lua
        .exec(
            "continuation_capacity",
            b"return pcall(pcall, pcall, pcall, pcall, pcall, probe)",
        )
        .unwrap();
    assert_eq!(values[..6], [Value::Boolean(true); 6]);
    assert_eq!(values[6..], [Value::Number(47.0)]);
}

#[test]
fn comparator_sort_reserves_partition_storage_once_per_capacity_growth() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut lua = fresh_gc_lua();
    lua.set_limits(Limits::DEFAULT).unwrap();
    let largest = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&largest);
    let cmp = lua
        .function(
            "compare",
            Arc::new(move |vm, args| {
                let Some(super::cont::ContKind::TableSort(sort)) =
                    vm.conts.last().map(|cont| &cont.kind)
                else {
                    panic!("expected a sort continuation");
                };
                let capacity = sort.machine.ranges.capacity();
                assert!(matches!(capacity, 0 | 8 | 16));
                assert_eq!(sort.ranges_charged, capacity * 16);
                observed.fetch_max(capacity, Ordering::Relaxed);
                let left = vm.check_integer(args, 0)?;
                let right = vm.check_integer(args, 1)?;
                vm.results(&[Value::Boolean(left < right)])
            }),
        )
        .unwrap();
    lua.set_global("compare", cmp).unwrap();
    lua.exec(
        "sort_partition_storage",
        br#"
        local values = {}
        for i = 1, 2048 do values[i] = 2049 - i end
        table.sort(values, compare)
        for i = 1, 2048 do assert(values[i] == i) end
        "#,
    )
    .unwrap();
    assert_eq!(largest.load(Ordering::Relaxed), 16);
}

/// A table of `{i}` tables at keys 2..=count in its hash part, rooted by a global; marking started and run until the
/// table's hash entries are half traced. Returns the interpreter, stopped there.
fn half_traced(count: usize) -> Lua {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(1 << 40)
            .with_fuel_per_tick(1 << 40),
        Keys {
            hash: [193, 271],
            random: 0,
        },
    )
    .expect("state");
    lua.set_gc_stress(GcStress::Off);
    let source = format!("t = {{}} for i = 2, {count} do t[i] = {{i}} end");
    lua.exec("prepare", source.as_bytes()).expect("prepares");
    lua.collect().expect("collects");
    let vm = lua.vm();
    vm.gc_start().expect("marking starts");
    for _ in 0..1_000_000 {
        if matches!(&vm.heap.partial, Some(Partial::Table { entries, .. })
            if *entries < count / 2 && *entries > count / 4)
        {
            return lua;
        }
        vm.trace_gray(16).expect("traces");
    }
    panic!("the table is never half traced");
}

/// Runs `source` (marking goes on at its instructions), finishes the collection, and checks every `t[i][1] == i`.
fn mutate_then_check(mut lua: Lua, count: usize, source: &str) {
    assert_eq!(lua.vm().heap.phase, Phase::Marking);
    lua.exec("mutate", source.as_bytes()).expect("mutates");
    lua.collect().expect("collects");
    let check = format!("for i = 2, {count} do assert(t[i][1] == i, i) end");
    lua.exec("check", check.as_bytes())
        .expect("every value is alive");
    assert_eq!(lua.vm().heap.phase, Phase::Idle);
}

#[test]
fn a_migration_into_the_array_while_the_hash_is_half_traced_keeps_the_moved_values() {
    let count = 40_000;
    let lua = half_traced(count);
    // t[1] moves every t[2..] from the hash part to the array part, entries not traced yet included.
    mutate_then_check(lua, count, "t[1] = {1}");
}

#[test]
fn a_hash_rebuild_while_the_hash_is_half_traced_keeps_the_moved_entries() {
    let count = 40_000;
    let lua = half_traced(count);
    // Removing keys, then adding enough new ones, rebuilds the hash part: live entries move down.
    mutate_then_check(
        lua,
        count,
        "for i = 1, 5000 do t[-i] = i end for i = 1, 5000 do t[-i] = nil end for i = 5001, 60000 do t[-i] = i end",
    );
}

/// A coroutine traced before it runs, then moving old objects onto its stack (from a table not traced yet, which then
/// forgets them) and yielding: it is traced again, and the objects survive. The table is large, and its array traced
/// from the end, so that its first items are not reached before the coroutine moves them.
#[test]
fn a_coroutine_traced_before_it_runs_is_traced_again_when_it_stops() {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(1 << 40)
            .with_fuel_per_tick(1 << 40),
        Keys {
            hash: [193, 271],
            random: 0,
        },
    )
    .expect("state");
    let co = lua
        .exec(
            "prepare",
            b"t = {} for i = 1, 100000 do t[i] = {i} end
              co = coroutine.create(function()
                  coroutine.yield()
                  local a, b, c = t[1], t[2], t[3]
                  t[1], t[2], t[3] = nil, nil, nil
                  coroutine.yield()
                  assert(a[1] == 1 and b[1] == 2 and c[1] == 3)
              end)
              coroutine.resume(co)
              return co",
        )
        .expect("prepares")[0];
    lua.collect().expect("collects");
    let vm = lua.vm();
    vm.gc_start().expect("marking starts");
    vm.trace(SlotVal::from_validated(co));
    while let Some(Partial::Thread { .. }) = &vm.heap.partial {
        vm.trace_gray(1).expect("traces the coroutine");
    }
    assert_eq!(vm.heap.phase, Phase::Marking);
    lua.exec("move", b"assert(coroutine.resume(co))")
        .expect("moves the objects");
    lua.collect().expect("collects");
    lua.exec("check", b"assert(coroutine.resume(co))")
        .expect("the moved objects are alive");
}

const AMPLE: u64 = 1 << 40;

/// A script that makes garbage of every kind (enough strings that the string index grows and then shrinks), keeps
/// some, collects, and keeps more; and a check of what it keeps, true for any prefix of the script that ran.
const COLLECTED: &str = "
    live = {}
    for i = 1, 1100 do local s = 'k' .. i end
    for i = 1, 40 do live[i] = {i, tostring(i)} end
    local cell = 0
    for i = 1, 60 do local f = function() cell = cell + i return cell end f() local t = {f} end
    local co = coroutine.create(function() local x = {7} coroutine.yield() return x end)
    coroutine.resume(co)
    held = co
    local done = coroutine.wrap(function() return {} end) done()
    collectgarbage()
    for i = 1, 40 do live[i][3] = {i} end
    for i = 1, 300 do local s = 'm' .. i end";
const CHECK: &str = "
    for i, v in ipairs(live or {}) do
        assert(v[1] == i and v[2] == tostring(i) and (v[3] == nil or v[3][1] == i))
    end
    assert(held == nil or coroutine.status(held) == 'suspended')
    assert(getmetatable(kept).tag == 'kept')
    return true";

/// A new interpreter in `stress` with the script and its check loaded, a userdata kept and one left as garbage.
fn collected(stress: GcStress, script: &str) -> (Lua, Value, Value) {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(AMPLE)
            .with_fuel_per_tick(AMPLE),
        Keys {
            hash: [193, 271],
            random: 0,
        },
    )
    .expect("state");
    lua.set_gc_stress(stress);
    let run = lua.load("script", script.as_bytes()).expect("compiles");
    let check = lua.load("check", CHECK.as_bytes()).expect("compiles");
    let vm = lua.vm();
    let metatable = vm.new_table().expect("metatable");
    let (key, tag) = (
        vm.new_string(b"tag").expect("key"),
        vm.new_string(b"kept").expect("tag"),
    );
    vm.raw_set(metatable, key, tag).expect("field");
    let kept = vm.userdata(1u8, Some(metatable), 0).expect("userdata");
    vm.userdata(2u8, None, 0).expect("garbage userdata");
    lua.set_global("kept", kept).expect("global");
    for function in [run, check] {
        lua.pin(function).expect("root fits");
    }
    (lua, run, check)
}

/// The script's whole cost in `stress`.
fn cost(stress: GcStress, script: &str) -> u64 {
    let (mut lua, run, _) = collected(stress, script);
    lua.begin_tick();
    lua.call(run, &[]).expect("runs with ample fuel");
    AMPLE - lua.tick_fuel_left()
}

/// Stops the script by fuel at every `stride`-th fuel of its cost, then calls the check, collects whole and checks
/// again: whatever the collection was doing when the fuel ran out, the next call resumes it.
fn resumes_after_every_fuel_stop(stress: GcStress, script: &str, stride: usize) {
    let full = cost(stress, script);
    for fuel in (1..=full).step_by(stride) {
        let (mut lua, run, check) = collected(stress, script);
        lua.vm().limits.fuel_per_call = fuel;
        lua.begin_tick();
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lua.call(run, &[])));
        let stopped = stopped
            .unwrap_or_else(|_| panic!("{stress:?}, fuel {fuel} of {full}: the script panicked"));
        assert!(
            stopped.is_ok() || matches!(stopped, Err(Error::Limit(Limit::FuelPerCall))),
            "{stress:?}, fuel {fuel} of {full}: {stopped:?}"
        );
        lua.vm().limits.fuel_per_call = AMPLE;
        for round in 0..2 {
            lua.begin_tick();
            let resumed =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lua.call(check, &[])));
            let resumed = resumed.unwrap_or_else(|_| {
                panic!("{stress:?}, fuel {fuel} of {full}: the next call panicked")
            });
            assert_eq!(
                resumed,
                Ok(vec![Value::Boolean(true)]),
                "{stress:?}, fuel {fuel} of {full}, round {round}"
            );
            lua.collect()
                .unwrap_or_else(|error| panic!("{stress:?}, fuel {fuel} of {full}: {error}"));
        }
    }
}

#[test]
fn a_collection_stopped_by_fuel_anywhere_resumes_on_the_next_call() {
    resumes_after_every_fuel_stop(GcStress::Off, COLLECTED, 1);
}

#[test]
fn an_incremental_collection_stopped_by_fuel_anywhere_resumes_on_the_next_call() {
    resumes_after_every_fuel_stop(GcStress::Incremental, COLLECTED, 1);
}

/// A full collection at every instruction makes every fuel a collection's: a smaller script, every fuel of it.
#[test]
fn a_full_collection_stopped_by_fuel_anywhere_resumes_on_the_next_call() {
    let script = "live = {} for i = 1, 3 do live[i] = {i, tostring(i)} end local s = 'x' .. 1
        local co = coroutine.create(function() coroutine.yield() end) coroutine.resume(co) held = co";
    resumes_after_every_fuel_stop(GcStress::Full, script, 1);
}

/// An interpreter that ran `prepare` (with a 100000-item array `t` of `{i}`, traced from its end so that its first
/// items stay untraced for some hundreds of instructions), collected, then started marking.
fn marking(prepare: &str) -> Lua {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(AMPLE)
            .with_fuel_per_tick(AMPLE),
        Keys {
            hash: [193, 271],
            random: 0,
        },
    )
    .expect("state");
    let source = format!("t = {{}} for i = 1, 100000 do t[i] = {{i}} end {prepare}");
    lua.exec("prepare", source.as_bytes()).expect("prepares");
    lua.collect().expect("collects");
    lua.vm().gc_start().expect("marking starts");
    lua
}

/// Runs `moves` while marking, finishes the collection and runs `check`.
fn moved_then_checked(mut lua: Lua, moves: &str, check: &str) {
    assert_eq!(lua.vm().heap.phase, Phase::Marking);
    lua.exec("moves", moves.as_bytes()).expect("moves");
    lua.collect().expect("collects");
    lua.exec("check", check.as_bytes())
        .expect("what was moved is alive");
}

/// A value stored into an upvalue cell already traced is grayed by the store.
#[test]
fn a_store_into_a_traced_cell_keeps_the_value_stored() {
    let mut lua = marking("local c f = function(v) if v then c = v end return c end");
    let f = lua.exec("f", b"return f").expect("f")[0];
    let vm = lua.vm();
    let Value::Function(id) = f else {
        panic!("a function")
    };
    let Function::Lua { upvalues, .. } = vm.heap.functions.get(id.to_local()) else {
        panic!("a Lua function")
    };
    let cell = upvalues.as_slice()[0];
    vm.trace(SlotVal::from_validated(f));
    vm.trace(cell);
    moved_then_checked(lua, "f(t[1]) t[1] = nil", "assert(f()[1] == 1)");
}

/// A closure made while marking is born marked: the cells it captures, made before marking and held by nothing
/// traced, are grayed when it is made.
#[test]
fn a_closure_made_while_marking_keeps_the_cells_it_captures() {
    let lua = marking("local o = {1} t[1] = function() return function() return o end end");
    moved_then_checked(lua, "g = t[1]() t[1] = nil", "assert(g()[1] == 1)");
}

/// A coroutine made while marking is born marked: its function, held by nothing traced, is grayed when it is made.
#[test]
fn a_coroutine_made_while_marking_keeps_its_function() {
    let lua = marking("local o = {1} t[1] = function() return o end");
    moved_then_checked(
        lua,
        "co = coroutine.create(t[1]) t[1] = nil",
        "local ok, o = coroutine.resume(co) assert(ok and o[1] == 1)",
    );
}

/// The handler of an `xpcall` a suspended coroutine is inside, held by nothing else, survives.
#[test]
fn a_suspended_coroutine_keeps_the_handler_of_its_xpcall() {
    let mut lua = marking(
        "co = coroutine.create(function()
             local o = {1}
             return xpcall(function() coroutine.yield() error('e') end, function() return o end)
         end)
         coroutine.resume(co)",
    );
    lua.collect().expect("collects");
    lua.exec(
        "check",
        b"local ok, handled, o = coroutine.resume(co) assert(ok and not handled and o[1] == 1)",
    )
    .expect("the handler is alive");
}

/// What a half-traced table has left is clamped to what it now holds: a rebuild that drops removed entries below
/// the cursor, or an array part shorter than when its trace began, ends the pieces instead of reading past them.
/// The cursors are set past the table's parts here (its values are scalars, so skipping a part loses nothing).
#[test]
fn a_half_traced_table_that_shrank_is_traced_to_its_end() {
    for (entries, array) in [(1000, None), (0, Some(1000))] {
        let mut lua = marking("u = {1, 2, [10] = 3}");
        let u = lua.exec("u", b"return u").expect("u")[0];
        let Value::Table(id) = u else {
            panic!("a table")
        };
        let vm = lua.vm();
        while vm.heap.partial.is_some() {
            vm.trace_gray(16).expect("ends the object half traced");
        }
        // Traced already or not: tracing it again in pieces is what is tested.
        let id = id.to_local();
        vm.heap.tables.mark_black(id);
        vm.heap.partial = Some(Partial::Table {
            id,
            entries,
            array,
            mode: crate::table::WeakMode::Strong,
        });
        vm.trace_gray(AMPLE as usize).expect("traces");
        assert!(vm.heap.partial.is_none(), "the pieces ended");
        lua.collect().expect("collects");
        lua.exec("check", b"assert(u[1] == 1 and u[10] == 3)")
            .expect("checks");
    }
}

/// A key whose entry was removed is not kept alive by the table it was removed from.
#[test]
fn a_removed_key_does_not_keep_its_object_alive() {
    let mut lua = marking("");
    lua.collect().expect("collects");
    let before = lua.vm().heap.tables.live();
    lua.exec("remove", b"local k = {} h = {} h[k] = 1 h[k] = nil")
        .expect("removes");
    lua.collect().expect("collects");
    assert_eq!(
        lua.vm().heap.tables.live(),
        before + 1,
        "only `h` is left of the two tables"
    );
}

/// An array part shifted up while half traced (a prepend that moves values without writing them) keeps the moved
/// values: `Heap::array_shifted` grows the untraced part by the shift. Without it the values moved past the cursor
/// would be swept while still in the table.
#[test]
fn values_shifted_past_a_half_traced_array_cursor_are_still_traced() {
    let mut lua = marking("u = {} for i = 1, 20000 do u[i] = {i} end");
    let Value::Table(u) = lua.exec("u", b"return u").expect("u")[0] else {
        panic!("a table")
    };
    let u = u.to_local();
    let vm = lua.vm();
    let mut gap = None;
    for _ in 0..1_000_000 {
        match &vm.heap.partial {
            Some(Partial::Table {
                id,
                array: Some(from),
                ..
            }) if *id == u && *from < 15_000 => {
                gap = Some(20_000 - *from);
                break;
            }
            _ => {
                vm.trace_gray(16).expect("traces");
            }
        }
    }
    let gap = gap.expect("the array part is half traced");
    vm.heap.tables.get_mut(u).shift_array(gap);
    vm.heap.array_shifted(u, gap);
    lua.collect().expect("collects");
    let check = format!("for i = 1, 20000 do assert(u[i + {gap}][1] == i, i) end");
    lua.exec("check", check.as_bytes())
        .expect("every shifted value is alive");
}

/// Coroutines resuming one another hold each other through their callers' stacks: a chain of them, made inline and
/// held by nothing else, survives collections at its innermost level in every collector mode.
#[test]
fn a_chain_of_resumed_coroutines_survives_collections_at_its_innermost_level() {
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let mut lua = Lua::new(
            Limits::DEFAULT
                .with_fuel_per_call(AMPLE)
                .with_fuel_per_tick(AMPLE),
            Keys {
                hash: [193, 271],
                random: 0,
            },
        )
        .expect("state");
        lua.set_gc_stress(stress);
        lua.exec(
            "chain",
            b"local function level(d)
                  local o = {d}
                  if d == 0 then collectgarbage() collectgarbage() return o[1] end
                  local inner = coroutine.wrap(level)(d - 1)
                  collectgarbage()
                  return o[1] + inner
              end
              assert(coroutine.wrap(level)(20) == 210)
              local ok, sum = coroutine.resume(coroutine.create(level), 20)
              assert(ok and sum == 210)",
        )
        .unwrap_or_else(|error| panic!("{stress:?}: {error}"));
    }
}

/// The worklist's storage is memory: what it grows by while marking is counted as it grows.
#[test]
fn the_collectors_worklist_counts_as_memory_while_it_grows() {
    let mut lua = marking("w = {} for i = 1, 20000 do w[i] = {} end");
    let vm = lua.vm();
    let (memory, worklist) = (vm.heap.memory, vm.heap.gray.bytes());
    for _ in 0..64 {
        vm.trace_gray(super::TRACE_PIECE).expect("traces");
    }
    let grown = vm.heap.gray.bytes() - worklist;
    assert!(grown > 0, "tracing a table of tables grows the worklist");
    assert_eq!(vm.heap.memory - memory, grown, "and only the worklist grew");
}

/// Advances `lua` from `Phase::Idle` through marking into `Phase::Sweeping` at `SweepArena::Strings` (cursor 0).
fn enter_sweeping(lua: &mut Lua) {
    let vm = lua.vm();
    assert_eq!(vm.heap.phase, Phase::Idle);
    vm.gc_start().expect("marking starts");
    vm.gc_advance(usize::MAX).expect("marking finishes");
    assert_eq!(vm.heap.phase, Phase::Sweeping);
    assert_eq!(vm.gc_arena, super::SweepArena::Strings);
}

/// Advances sweeping until `vm.gc_arena == target` (with its cursor still at 0).
fn sweep_until_arena(lua: &mut Lua, target: super::SweepArena) {
    let vm = lua.vm();
    assert_eq!(vm.heap.phase, Phase::Sweeping);
    while vm.gc_arena != target {
        assert_ne!(
            vm.gc_arena,
            super::SweepArena::Done,
            "reached Done before {target:?}"
        );
        vm.gc_advance(1).expect("sweep step");
    }
    assert_eq!(vm.heap.phase, Phase::Sweeping);
    assert_eq!(vm.gc_arena, target);
}

fn fresh_gc_lua() -> Lua {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(AMPLE)
            .with_fuel_per_tick(AMPLE),
        Keys {
            hash: [193, 271],
            random: 0,
        },
    )
    .expect("state");
    lua.set_gc_stress(GcStress::Off);
    lua.collect().expect("baseline collect");
    // Explicit-GC unit tests advance the collector directly and verify fuel-sliced resumability.
    lua.vm().gc_charge_fuel = true;
    lua
}

/// Exact reproduction of the `Phase::Sweeping` dead-handle resurrection bug:
/// after `SweepArena::Strings` frees an unmarked table's string keys/values, before `SweepArena::Tables`
/// frees the table itself, every host operation on that condemned table must reject it as stale instead of
/// reading, mutating, or pinning it (which would leave a freed generation in `vm.pinned` and panic on the next GC).
#[test]
fn condemned_table_during_sweeping_is_rejected_and_cannot_be_pinned() {
    let mut lua = fresh_gc_lua();
    let live_fn = lua.load("live_fn", b"return 1").expect("fn");
    lua.pin(live_fn).expect("pin fn");
    let (dead_table, live_key) = {
        let vm = lua.vm();
        let table = vm.new_table().expect("dead table");
        let meta = vm.new_table().expect("dead meta");
        let dead_key = vm.new_string(b"condemned_unique_key").expect("dead key");
        let dead_val = vm.new_string(b"condemned_unique_val").expect("dead val");
        vm.raw_set(table, dead_key, dead_val).expect("set dead");
        vm.set_metatable(table, Some(meta)).expect("set meta");
        let live_key = vm.new_string(b"live_probe_key").expect("live key");
        vm.pin(live_key).expect("pin live key");
        (table, live_key)
    };

    enter_sweeping(&mut lua);
    // Sweep Strings completely so dead_key and dead_val are already freed while dead_table is still unswept.
    sweep_until_arena(&mut lua, super::SweepArena::Tables);
    let check_str = lua
        .vm()
        .new_string(b"other_alloc_check")
        .expect("alloc string");
    assert!(lua.bytes(check_str).is_some());

    {
        let vm = lua.vm();
        assert!(
            vm.raw_get(dead_table, Value::Nil).is_err(),
            "raw_get(nil) on condemned table must fail"
        );
        assert!(
            vm.raw_get(dead_table, live_key).is_err(),
            "raw_get on condemned table must fail"
        );
        assert!(
            vm.raw_set(dead_table, live_key, Value::Number(1.0))
                .is_err(),
            "raw_set on condemned table must fail"
        );
        assert!(
            vm.raw_next(dead_table, Value::Nil).is_err(),
            "raw_next on condemned table must fail"
        );
        assert!(
            vm.raw_get_field(dead_table, b"x").is_err(),
            "raw_get_field on condemned table must fail"
        );
        assert!(
            vm.raw_set_field(dead_table, b"x", Value::Number(1.0))
                .is_err(),
            "raw_set_field on condemned table must fail"
        );
        assert!(
            vm.set_metatable(dead_table, None).is_err(),
            "set_metatable on condemned table must fail"
        );
        assert!(
            vm.userdata(1u8, Some(dead_table), 0).is_err(),
            "userdata with condemned metatable must fail"
        );
        assert!(
            vm.observe_missing_reads(&[dead_table], None).is_err(),
            "observe_missing_reads on condemned table must fail"
        );
        assert!(
            vm.pin(Value::Table(dead_table)).is_err(),
            "Vm::pin on condemned table must fail"
        );
    }
    assert!(
        lua.pin(Value::Table(dead_table)).is_err(),
        "Lua::pin on condemned table must fail"
    );
    assert!(
        lua.set_global("dead", Value::Table(dead_table)).is_err(),
        "Lua::set_global with condemned table must fail"
    );
    assert!(
        lua.set_env(live_fn, dead_table).is_err(),
        "Lua::set_env with condemned table must fail"
    );

    // Finish sweeping, reuse the freed table slot (bumping its generation), and run repeated GC cycles.
    lua.collect().expect("finish sweep + collect");
    let _reused = lua.vm().new_table().expect("reuse slot");
    lua.collect().expect("next collect must not panic");
    lua.collect().expect("second collect must not panic");
}

/// Every GC object type (`String`, `Table`, `Function`, `Userdata`, `Thread`, `Cell`) condemned at the end of
/// marking must be treated as already collected across all host ingress and read APIs while sweeping is in progress.
#[test]
fn condemned_handles_of_every_gc_type_are_rejected_during_sweeping() {
    let mut lua = fresh_gc_lua();
    let live_table = lua.vm().new_table().expect("live table");
    let live_env = lua.vm().new_table().expect("live env");
    lua.pin(Value::Table(live_table)).expect("pin live table");
    lua.pin(Value::Table(live_env)).expect("pin live env");

    // 1. Allocate padding strings so the victim string sits past the first few swept slots.
    for i in 0..32 {
        lua.vm()
            .new_string(format!("pad_string_{i}").as_bytes())
            .expect("pad string");
    }
    let dead_string = lua
        .vm()
        .new_string(b"condemned_victim_string")
        .expect("dead string");

    // 2. Condemned table (with padding so we can also test mid-arena sweep).
    for _ in 0..16 {
        lua.vm().new_table().expect("pad table");
    }
    let dead_table = lua.vm().new_table().expect("dead table");

    // 3. Condemned Lua function with unique string constant and dedicated env table.
    let dead_fn = lua
        .load("dead_fn", b"return 'condemned_proto_constant'")
        .expect("dead fn");
    let dead_fn_env = lua.vm().new_table().expect("dead fn env");
    lua.set_env(dead_fn, dead_fn_env).expect("set dead fn env");

    // 4. Condemned cell.
    let dead_cell = lua.vm().heap.new_cell(SlotVal::number(42.0)).expect("cell");
    let dead_cell_handle = {
        let vm = lua.vm_ref();
        vm.heap.cells.full_handle(dead_cell, vm.owner)
    };

    // 5. Condemned userdata with dedicated metatable.
    let dead_ud_meta = lua.vm().new_table().expect("dead ud meta");
    let dead_ud = lua
        .vm()
        .userdata(99u64, Some(dead_ud_meta), 0)
        .expect("dead ud");

    // 6. Condemned suspended coroutine holding live-at-creation table/string on its stack.
    let dead_thread = lua
        .exec(
            "make_co",
            b"local co = coroutine.create(function()
                  local t = { 'condemned_thread_str' }
                  coroutine.yield(t)
                  return t[1]
              end)
              coroutine.resume(co)
              return co",
        )
        .expect("make co")[0];
    assert!(matches!(dead_thread, Value::Thread(_)));

    enter_sweeping(&mut lua);

    // Phase 1: SweepArena::Strings (cursor 0, victim string not yet swept).
    assert!(
        lua.bytes(dead_string).is_none(),
        "bytes() must reject condemned string"
    );
    assert!(
        lua.vm().pin(dead_string).is_err(),
        "pin() must reject condemned string"
    );
    assert!(
        lua.vm()
            .raw_set(live_table, dead_string, Value::Number(1.0))
            .is_err(),
        "raw_set() must reject condemned string key"
    );
    assert!(
        lua.set_global("dead_str", dead_string).is_err(),
        "set_global() must reject condemned string"
    );

    // Phase 2: SweepArena::Tables (Strings already swept!). Advance partially into Tables but stay before dead_table.
    sweep_until_arena(&mut lua, super::SweepArena::Tables);
    let dead_table_idx = dead_table.0.index() as usize;
    if dead_table_idx > 2 {
        lua.vm().gc_advance(2).expect("partial tables sweep");
        assert!(lua.vm().heap.tables.swept_cursor() <= dead_table_idx);
    }
    assert!(lua.vm().raw_get(dead_table, Value::Nil).is_err());
    assert!(lua.vm().pin(Value::Table(dead_table)).is_err());

    // Phase 3: SweepArena::Functions (Strings and Tables already swept: proto constants & env table are freed!).
    sweep_until_arena(&mut lua, super::SweepArena::Functions);
    assert!(
        lua.env(dead_fn).is_none(),
        "Lua::env must reject condemned function"
    );
    assert!(
        lua.vm().instantiate_chunk(dead_fn).is_err(),
        "instantiate_chunk must reject condemned function"
    );
    assert!(
        lua.set_env(dead_fn, live_env).is_err(),
        "set_env must reject condemned function"
    );
    assert!(
        lua.call(dead_fn, &[]).is_err(),
        "call must reject condemned function"
    );
    assert!(
        lua.vm().pin(dead_fn).is_err(),
        "pin must reject condemned function"
    );

    // Phase 4: SweepArena::Cells.
    sweep_until_arena(&mut lua, super::SweepArena::Cells);
    let vm = lua.vm_ref();
    assert!(
        vm.heap
            .cells
            .try_get(dead_cell_handle, vm.heap.phase)
            .is_none(),
        "the cell arena must reject a condemned handle"
    );

    // Phase 5: SweepArena::Userdata (metatable already freed!).
    sweep_until_arena(&mut lua, super::SweepArena::Userdata);
    assert!(
        lua.userdata_ref::<u64>(dead_ud).is_none(),
        "userdata_ref must reject condemned userdata"
    );
    assert!(
        lua.userdata_mut::<u64>(dead_ud).is_none(),
        "userdata_mut must reject condemned userdata"
    );
    assert!(
        lua.vm().pin(dead_ud).is_err(),
        "pin must reject condemned userdata"
    );
    assert!(
        lua.set_global("dead_ud", dead_ud).is_err(),
        "set_global must reject condemned userdata"
    );

    // Phase 6: SweepArena::Threads (stack objects already freed!).
    sweep_until_arena(&mut lua, super::SweepArena::Threads);
    assert!(
        lua.vm().pin(dead_thread).is_err(),
        "pin must reject condemned thread"
    );
    assert!(
        lua.set_global("dead_co", dead_thread).is_err(),
        "set_global must reject condemned thread"
    );
    let resume = lua
        .exec("get_resume", b"return coroutine.resume")
        .expect("resume")[0];
    assert!(
        lua.call(resume, &[dead_thread]).is_err(),
        "coroutine.resume via Lua::call must reject condemned thread"
    );

    // Also verify host callbacks returning or throwing a condemned value are rejected cleanly.
    lua.collect().expect("finish sweep");
    let dead_for_cb = lua.vm().new_table().expect("dead for cb");
    let return_dead = lua
        .function(
            "return_dead",
            std::sync::Arc::new(move |vm, _| vm.results(&[Value::Table(dead_for_cb)])),
        )
        .expect("return_dead");
    let throw_dead = lua
        .function(
            "throw_dead",
            std::sync::Arc::new(move |_, _| {
                Err(crate::LuaError::runtime(
                    Value::Table(dead_for_cb),
                    crate::Traceback::default(),
                    false,
                ))
            }),
        )
        .expect("throw_dead");
    lua.pin(return_dead).expect("pin return_dead");
    lua.pin(throw_dead).expect("pin throw_dead");

    enter_sweeping(&mut lua);
    sweep_until_arena(&mut lua, super::SweepArena::Tables);
    assert!(
        lua.call(return_dead, &[]).is_err(),
        "Vm::results must reject condemned handle"
    );
    assert!(
        lua.call(throw_dead, &[]).is_err(),
        "host callback throwing condemned handle must be rejected"
    );
    lua.collect().expect("clean finish");
    lua.collect().expect("clean second collect");
}

/// Live objects (marked before sweeping, already swept, or newly allocated during sweeping) must stay valid
/// across all sweep cursor positions, including unpinned-but-Lua-referenced tables re-pinned during `Phase::Sweeping`.
#[test]
fn live_handles_remain_valid_throughout_sweeping_and_repeated_collections() {
    let mut lua = fresh_gc_lua();
    let live_table = lua.vm().new_table().expect("live table");
    let key = lua.vm().new_string(b"tag").expect("key");
    let val = lua.vm().new_string(b"alive_tag").expect("val");
    lua.vm().raw_set(live_table, key, val).expect("set field");
    lua.set_global("held_by_lua", Value::Table(live_table))
        .expect("global holds table");

    let live_ud = lua.vm().userdata(123u64, None, 0).expect("live ud");
    lua.set_global("held_ud", live_ud).expect("global holds ud");
    let live_fn = lua.load("kept_fn", b"return 7").expect("live fn");
    lua.set_global("held_fn", live_fn).expect("global holds fn");
    let live_str = lua.vm().new_string(b"held_string_val").expect("live str");
    lua.set_global("held_str", live_str)
        .expect("global holds str");

    enter_sweeping(&mut lua);

    // Before SweepArena::Strings finishes: live_str is marked and valid.
    assert_eq!(lua.bytes(live_str), Some(b"held_string_val".as_slice()));

    // Before SweepArena::Tables runs (marked, unswept): live_table is valid and re-pinnable!
    sweep_until_arena(&mut lua, super::SweepArena::Tables);
    assert_eq!(
        lua.vm().raw_get(live_table, key).expect("live raw_get"),
        val
    );
    lua.vm().pin(Value::Table(live_table)).expect("re-pin live");

    // Newly allocated table during sweeping (born marked when >= cursor, unmarked when < cursor) is live too.
    let born_during_sweep = lua.vm().new_table().expect("born during sweep");
    lua.vm()
        .raw_set_field(born_during_sweep, b"n", Value::Number(9.0))
        .expect("write born");
    lua.pin(Value::Table(born_during_sweep))
        .expect("pin born during sweep");

    // Before SweepArena::Functions / Userdata: marked live handles stay accessible.
    sweep_until_arena(&mut lua, super::SweepArena::Functions);
    assert!(lua.env(live_fn).is_some());
    assert!(lua.vm().instantiate_chunk(live_fn).is_ok());
    assert_eq!(lua.userdata_ref::<u64>(live_ud), Some(&123));
    *lua.userdata_mut::<u64>(live_ud).expect("live ud mut") = 456;

    // After Tables finished sweeping (swept == usize::MAX): live_table and born_during_sweep remain valid!
    assert_eq!(
        lua.vm().raw_get(live_table, key).expect("post-sweep get"),
        val
    );
    assert_eq!(
        lua.vm()
            .raw_get_field(born_during_sweep, b"n")
            .expect("born post-sweep get"),
        Value::Number(9.0)
    );

    // Finish sweeping and run two more full collections; verify all data survived intact.
    lua.collect().expect("collect 1");
    lua.collect().expect("collect 2");
    assert_eq!(lua.userdata_ref::<u64>(live_ud), Some(&456));
    assert_eq!(lua.vm().raw_get(live_table, key).expect("final get"), val);
    assert_eq!(
        lua.vm()
            .raw_get_field(born_during_sweep, b"n")
            .expect("final born get"),
        Value::Number(9.0)
    );
    lua.vm().unpin(Value::Table(live_table)).expect("unpin");
    lua.vm()
        .unpin(Value::Table(born_during_sweep))
        .expect("unpin born");
}

/// During `Phase::Marking` (nothing has been swept yet), reviving an unpinned host handle via `pin` must
/// gray it through the write barrier so the object and all of its children survive the collection.
#[test]
fn unpinned_host_handles_revived_during_marking_keep_their_children_alive() {
    let mut lua = fresh_gc_lua();
    let table = lua.vm().new_table().expect("table");
    let meta = lua.vm().new_table().expect("meta");
    let k = lua.vm().new_string(b"marking_revive_k").expect("k");
    let v = lua.vm().new_string(b"marking_revive_v").expect("v");
    lua.vm().raw_set(table, k, v).expect("set");
    lua.vm().set_metatable(table, Some(meta)).expect("set meta");
    let mk = lua.vm().new_string(b"meta_tag").expect("mk");
    let mv = lua.vm().new_string(b"meta_alive").expect("mv");
    lua.vm().raw_set(meta, mk, mv).expect("set meta field");

    let ud_meta = lua.vm().new_table().expect("ud meta");
    let ud = lua.vm().userdata(77u64, Some(ud_meta), 0).expect("ud");

    let func = lua
        .load("revived_fn", b"return 'revived_fn_const'")
        .expect("func");

    // Start marking while none of these are rooted.
    lua.vm().gc_start().expect("gc_start");
    assert_eq!(lua.vm().heap.phase, Phase::Marking);

    // Revive them via raw_get + pin during Phase::Marking.
    assert!(lua.vm().raw_get(table, Value::Nil).is_ok());
    lua.pin(Value::Table(table)).expect("pin table in marking");
    lua.pin(ud).expect("pin ud in marking");
    lua.pin(func).expect("pin func in marking");

    // Finish this collection and run two more full collections.
    lua.collect().expect("collect 1");
    lua.collect().expect("collect 2");

    // Verify every revived object and all its children survived intact.
    let got = lua
        .vm()
        .raw_get_field(table, b"marking_revive_k")
        .expect("field survived");
    assert_eq!(lua.bytes(got), Some(b"marking_revive_v".as_slice()));
    assert_eq!(lua.userdata_ref::<u64>(ud), Some(&77));
    let res = lua.call(func, &[]).expect("func survived");
    assert_eq!(lua.bytes(res[0]), Some(b"revived_fn_const".as_slice()));
}

/// End-to-end stress test of a host weak-identity handle cache (retire/unpin handles, validate with
/// `raw_get(table, nil)` before re-pinning) under `GcStress::Incremental`.
#[test]
fn host_handle_cache_under_incremental_gc_stress_never_resurrects_condemned_tables() {
    use std::sync::{Arc, Mutex};

    let mut lua = fresh_gc_lua();
    lua.set_gc_stress(GcStress::Incremental);

    let cached: Arc<Mutex<Option<crate::TableId>>> = Arc::new(Mutex::new(None));
    let pinned: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));

    let acquire = {
        let cached = Arc::clone(&cached);
        let pinned = Arc::clone(&pinned);
        lua.function(
            "acquire",
            Arc::new(move |vm, _| {
                let maybe_table = *cached.lock().unwrap();
                if let Some(table) = maybe_table {
                    if *pinned.lock().unwrap() {
                        return vm.results(&[Value::Table(table)]);
                    }
                    match vm.raw_get(table, Value::Nil) {
                        Ok(_) => {
                            vm.pin(Value::Table(table))?;
                            *pinned.lock().unwrap() = true;
                            return vm.results(&[Value::Table(table)]);
                        }
                        Err(crate::LuaError::Limit(limit)) => {
                            return Err(crate::LuaError::Limit(limit));
                        }
                        Err(_) => {
                            *cached.lock().unwrap() = None;
                        }
                    }
                }
                let table = vm.new_table()?;
                vm.pin(Value::Table(table))?;
                *cached.lock().unwrap() = Some(table);
                *pinned.lock().unwrap() = true;
                vm.results(&[Value::Table(table)])
            }),
        )
        .expect("acquire")
    };
    let retire = {
        let cached = Arc::clone(&cached);
        let pinned = Arc::clone(&pinned);
        lua.function(
            "retire",
            Arc::new(move |vm, _| {
                if *pinned.lock().unwrap() {
                    if let Some(table) = *cached.lock().unwrap() {
                        vm.unpin(Value::Table(table))?;
                    }
                    *pinned.lock().unwrap() = false;
                }
                Ok(0)
            }),
        )
        .expect("retire")
    };
    lua.set_global("acquire", acquire).expect("set acquire");
    lua.set_global("retire", retire).expect("set retire");

    lua.exec(
        "stress",
        b"for round = 1, 200 do
              local h = acquire()
              h['k_' .. round] = 'v_' .. round
              retire()
              -- Sometimes keep a Lua reference across incremental GC steps, sometimes drop it.
              if round % 3 == 0 then
                  local churn = {}
                  for i = 1, 40 do churn[i] = 's_' .. round .. '_' .. i end
                  local h2 = acquire()
                  assert(h2 == h, 'live Lua-referenced handle kept identity')
                  assert(h2['k_' .. round] == 'v_' .. round, 'custom field preserved')
              else
                  h = nil
                  for step = 1, 25 do
                      local tmp = { 'junk_' .. round .. '_' .. step }
                      if step % 5 == 0 then
                          local h2 = acquire()
                          h2.seen = round
                          retire()
                          h2 = nil
                      end
                  end
              end
          end
          collectgarbage()
          collectgarbage()",
    )
    .expect("incremental handle stress must not panic");
}

#[test]
fn free_root_double_free_does_not_corrupt_live_roots_and_set_root_rejects_freed() {
    let keys = Keys {
        hash: [193, 271],
        random: 0,
    };
    let mut lua = Lua::new(Limits::DEFAULT, keys).expect("new");
    let (r1, r2, t2) = lua
        .with_host_op(|vm| {
            let t1 = vm.new_table()?;
            let t2 = vm.new_table()?;
            vm.raw_set_field(t2, b"ok", Value::Number(42.0))?;
            let r1 = vm.alloc_root(Value::Table(t1))?;
            let r2 = vm.alloc_root(Value::Table(t2))?;
            // Double-freeing r1 must be a safe no-op and must NOT clear r2.
            vm.free_root(r1);
            vm.free_root(r1);
            assert!(
                vm.set_root(r1, Value::Number(1.0)).is_err(),
                "set_root on freed slot must fail"
            );
            Ok((r1, r2, t2))
        })
        .expect("setup");
    let _ = r1;
    lua.collect().expect("collect");
    let val = lua
        .with_host_op(|vm| {
            let v = vm.raw_get_field(t2, b"ok")?;
            vm.free_root(r2);
            Ok(v)
        })
        .expect("r2 must survive GC after double-free of r1");
    assert_eq!(val, Value::Number(42.0));

    // Allocating many roots and freeing them all should reclaim root_slots capacity on full GC.
    lua.with_host_op(|vm| {
        let mut ids = Vec::new();
        for i in 0..256 {
            ids.push(vm.alloc_root(Value::Number(i as f64))?);
        }
        for id in ids {
            vm.free_root(id);
        }
        vm.gc_collect()?;
        assert_eq!(vm.root_slots.bytes(), 0);
        Ok(())
    })
    .expect("root_slots shrink");
}

#[test]
fn set_limits_during_incremental_gc_preserves_zero_threshold() {
    let keys = Keys {
        hash: [193, 271],
        random: 0,
    };
    let mut lua = Lua::new(Limits::DEFAULT, keys).expect("new");
    lua.with_host_op(|vm| {
        let done = vm.gc_step(1)?;
        assert!(!done, "1-unit gc_step should leave collection in progress");
        assert_ne!(vm.heap.phase, Phase::Idle);
        vm.set_limits(Limits::DEFAULT)?;
        assert_eq!(
            vm.gc_threshold, 0,
            "gc_threshold must stay 0 while an incremental collection is in progress"
        );
        vm.gc_collect()?;
        Ok(())
    })
    .expect("set_limits during incremental GC");
}

#[test]
fn concat_values_restores_stack_and_pcall_restores_top_on_error() {
    let keys = Keys {
        hash: [193, 271],
        random: 0,
    };
    let mut lua = Lua::new(Limits::DEFAULT, keys).expect("new");
    lua.with_host_op(|vm| {
        let saved_top = vm.top;
        let bad_fn = Value::Number(123.0);
        let outcome = vm.pcall_with_handler(bad_fn, &[], Value::Nil)?;
        assert!(matches!(outcome, crate::PcallOutcome::Err(_)));
        assert_eq!(
            vm.top, saved_top,
            "pcall_with_handler must restore vm.top on error"
        );
        Ok(())
    })
    .expect("pcall top restore");
}

#[test]
fn rekey_during_marking_and_sweeping_preserves_live_tables_and_strings() {
    let keys = Keys {
        hash: [193, 271],
        random: 0,
    };
    let mut lua = Lua::new(Limits::DEFAULT, keys).expect("new");
    lua.exec(
        "setup",
        b"
        keep = { alpha = 1, beta = 2, [100] = 3 }
        keep.gone = 'temp'
        keep.gone = nil
        local junk = {}
        for i = 1, 200 do junk['dead_' .. i] = i end
        ",
    )
    .expect("setup");

    // Step into Marking, rekey, then step into Sweeping, rekey again, then complete GC.
    lua.with_host_op(|vm| {
        let _ = vm.gc_step(1)?;
        assert_eq!(vm.heap.phase, Phase::Marking);
        vm.set_keys(Keys {
            hash: [0x1234_5678_9abc_def0, 0x0fed_cba9_8765_4321],
            random: 7,
        });
        while vm.heap.phase == Phase::Marking {
            let _ = vm.gc_step(32)?;
        }
        assert_eq!(vm.heap.phase, Phase::Sweeping);
        vm.set_keys(Keys {
            hash: [0xaaaa_bbbb_cccc_dddd, 0x1111_2222_3333_4444],
            random: 9,
        });
        vm.gc_collect()?;
        Ok(())
    })
    .expect("rekey across GC phases");

    let out = lua
        .exec(
            "verify",
            b"return keep.alpha, keep.beta, keep[100], keep.gone",
        )
        .expect("verify");
    assert_eq!(
        out,
        vec![
            Value::Number(1.0),
            Value::Number(2.0),
            Value::Number(3.0),
            Value::Nil
        ]
    );
}

/// L-1: A `Function::Lua` closure created during `Phase::Marking` must trace its `proto`
/// (`constants`, `source`, nested `protos`, `gc_protos`), even if its parent factory becomes unreachable
/// before `gc_end_marking`.
#[test]
fn lua_closure_created_during_marking_traces_proto_constants_and_nested_protos() {
    // Factory sits at t[1] (the untraced end of a 100k array) and creates an inner closure whose
    // unique string constants live only inside its compiled `Proto`.
    let lua = marking(
        "t[1] = function()
             return function()
                 local inner = function() return 'l1_nested_proto_const' end
                 return 'l1_inner_proto_const', inner()
             end
         end",
    );
    moved_then_checked(
        lua,
        "g = t[1]() t[1] = nil",
        "local a, b = g()
         assert(a == 'l1_inner_proto_const', tostring(a))
         assert(b == 'l1_nested_proto_const', tostring(b))",
    );
}

/// L-1: `compile_chunk` (`loadstring`) during `Phase::Marking` must trace `proto` and preserve
/// `charged_protos` in `gc_protos` across `gc_end_sweep` (not lose the proto's byte accounting until
/// the next collection).
#[test]
fn compile_chunk_during_marking_traces_source_and_preserves_charged_protos_across_sweep() {
    let mut lua = marking("");
    assert_eq!(lua.vm().heap.phase, Phase::Marking);
    let body = format!("local s = 0\n{}\nreturn s", "s = s + 1\n".repeat(4000));
    let src_val = lua.string(body.as_bytes()).expect("src string");
    lua.set_global("chunk_src", src_val).expect("set chunk_src");
    lua.exec(
        "compile_in_marking",
        b"g = assert(loadstring(chunk_src, 'l1_compiled_chunk'))
          chunk_src = nil",
    )
    .expect("compile during marking");
    // Finish the in-progress marking+sweeping cycle (WITHOUT starting a second cycle).
    while lua.vm().heap.phase != Phase::Idle {
        lua.vm()
            .gc_advance(usize::MAX)
            .expect("finish in-progress cycle");
    }
    assert_eq!(lua.vm().heap.phase, Phase::Idle);
    let mem_after_first = lua.memory();
    // Proto bytes (~100 KiB) must not have been dropped during gc_end_sweep.
    lua.collect().expect("second full collect");
    let mem_after_second = lua.memory();
    assert!(
        mem_after_first + 4096 >= mem_after_second,
        "charged_protos was lost on gc_end_sweep: after_first={mem_after_first}, after_second={mem_after_second}"
    );
    lua.exec(
        "verify_loaded_fn",
        b"assert(g() == 4000)
          local info = debug.getinfo(g, 'S')
          assert(info.source == 'l1_compiled_chunk', tostring(info.source))",
    )
    .expect("compiled chunk and its source survived");
}

/// L-5: Three-color marking (`White -> Gray -> Black`) pushes each object to `Heap::gray` at most once,
/// preventing `table.move` (which collapses indices >= 2^31 to `i32::MIN`) from bypassing memory caps
/// during `Phase::Marking` for both tables and threads.
#[test]
fn table_move_during_marking_does_not_flood_gray_worklist_past_memory_cap() {
    for value_expr in ["{}", "coroutine.create(function() end)"] {
        let mut lua = Lua::new(
            Limits::DEFAULT
                .with_memory(2 << 20)
                .with_fuel_per_call(AMPLE)
                .with_fuel_per_tick(AMPLE),
            Keys {
                hash: [193, 271],
                random: 0,
            },
        )
        .expect("state");
        lua.set_gc_stress(GcStress::Off);
        // Keep `Phase::Marking` busy across the handful of instructions before `table.move` executes.
        let setup = format!(
            "pad = {{}} for i = 1, 10000 do pad[i] = i end
             src = {{ [-2147483648] = {value_expr} }}
             dst = {{}}"
        );
        lua.exec("setup", setup.as_bytes()).expect("setup");
        let flood = lua
            .load("flood", b"table.move(src, 2^31, 2^31 + 50000, 2^31, dst)")
            .expect("load flood");
        lua.pin(flood).expect("pin flood");
        lua.collect().expect("baseline collect");
        lua.vm().gc_start().expect("enter marking");
        assert_eq!(lua.vm().heap.phase, Phase::Marking);
        let gray_before = lua.vm().heap.gray.bytes();
        // 50,000 repeated writes of the same object to dst[i32::MIN] inside one native call.
        lua.call(flood, &[]).expect("table.move succeeds");
        assert_eq!(
            lua.vm().heap.phase,
            Phase::Marking,
            "table.move must have executed while still in Phase::Marking"
        );
        let gray_after = lua.vm().heap.gray.bytes();
        assert!(
            gray_after <= gray_before + 4096,
            "gray worklist flooded for {value_expr}: before={gray_before}, after={gray_after}"
        );
        let (memory, ceiling) = {
            let vm = lua.vm();
            (vm.heap.memory, vm.heap.ceiling())
        };
        assert!(
            memory <= ceiling,
            "memory exceeded ceiling for {value_expr}: memory={memory}, ceiling={ceiling}"
        );
        lua.collect().expect("clean finish");
    }
}

/// L-9: If `coroutine.yield` runs out of fuel inside `return_top`, `vm.yielding` must NOT remain `true`,
/// and `call_callback` must never leak a stale `yielding` flag into its caller.
#[test]
fn coroutine_yield_out_of_fuel_does_not_leave_yielding_flag_set() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut lua = fresh_gc_lua();
    // Build a coroutine that yields 200 arguments so `return_top(200)` charges 25 fuel.
    let make_co_src = format!(
        "local function make()
             return coroutine.create(function()
                 coroutine.yield({})
             end)
         end
         return make",
        vec!["1"; 200].join(",")
    );
    let make_fn = lua
        .exec("make_fn", make_co_src.as_bytes())
        .expect("make_fn")[0];
    lua.pin(make_fn).expect("pin make");
    let resume_fn = lua
        .exec("get_resume", b"return coroutine.resume")
        .expect("resume")[0];
    lua.pin(resume_fn).expect("pin resume");

    // Sweep every small fuel budget up to a successful yield (covering the exact `return_top` boundary).
    let mut reached_yield = false;
    for budget in 1..500u64 {
        let co = lua.call(make_fn, &[]).expect("fresh co")[0];
        let observed = Arc::new(AtomicBool::new(false));
        let observed_cb = Arc::clone(&observed);
        let wrapper = lua
            .function(
                "wrapper",
                Arc::new(move |vm, _| {
                    let saved = vm.heap.fuel.left;
                    vm.heap.fuel.left = budget;
                    let res = vm.call(resume_fn, &[co]);
                    observed_cb.store(vm.yielding, Ordering::Relaxed);
                    vm.heap.fuel.left = saved;
                    vm.results(&[Value::Boolean(res.is_ok())])
                }),
            )
            .expect("wrapper");
        let out = lua.call(wrapper, &[]).expect("wrapper returns cleanly");
        assert!(
            !observed.load(Ordering::Relaxed),
            "vm.yielding remained true after vm.call failed at fuel budget {budget}"
        );
        if out == vec![Value::Boolean(true)] {
            reached_yield = true;
            break;
        }
    }
    assert!(
        reached_yield,
        "sweep must reach successful yield to guarantee every boundary including return_top was tested"
    );
}

/// Changing a weak table's metatable or `__mode` field mid-`Phase::Marking` (including strengthening
/// back to Strong, swapping `"k"` <-> `"v"`, or calling `table.clear(mt)`) must never cause UAF or
/// lose newly strong entries. Objects start anchored at `t[1]`/`t[2]` (the untraced end of the 100k array)
/// so they survive `marking()`'s baseline collect, remain `White` when `w` is traced, and are then unanchored
/// from `t` right as `w`'s mode changes mid-marking.
#[test]
fn weak_table_mode_changes_during_marking_preserve_soundness_and_avoid_uaf() {
    let cases = [
        (
            "v_to_strong_via_setmetatable_nil",
            "t[1] = { 'v_nil_alive' }
             mt = { __mode = 'v' }
             w = setmetatable({ t[1] }, mt)",
            "t[1] = nil setmetatable(w, nil)",
            "assert(w[1] and w[1][1] == 'v_nil_alive')",
        ),
        (
            "v_to_strong_via_mode_nil",
            "t[1] = { 'v_mode_nil_alive' }
             mt = { __mode = 'v' }
             w = setmetatable({ t[1] }, mt)",
            "t[1] = nil mt.__mode = nil",
            "assert(w[1] and w[1][1] == 'v_mode_nil_alive')",
        ),
        (
            "k_to_strong_via_table_clear_mt",
            "t[1] = { 'k_clear_key' }
             t[2] = { 'k_clear_val' }
             mt = { __mode = 'k' }
             w = setmetatable({}, mt)
             w[t[1]] = t[2]",
            "t[1] = nil t[2] = nil require('table.clear')(mt)",
            "local k, v = next(w)
             assert(k and k[1] == 'k_clear_key' and v and v[1] == 'k_clear_val')",
        ),
        (
            "kv_to_strong_via_mode_empty",
            "t[1] = { 'kv_arr_alive' }
             t[2] = { 'kv_key' }
             t[3] = { 'kv_val' }
             mt = { __mode = 'kv' }
             w = setmetatable({ t[1] }, mt)
             w[t[2]] = t[3]",
            "t[1] = nil t[2] = nil t[3] = nil mt.__mode = ''",
            "assert(w[1] and w[1][1] == 'kv_arr_alive')
             local count = 0
             for k, v in pairs(w) do
                 count = count + 1
                 if type(k) == 'table' then assert(k[1] == 'kv_key' and v[1] == 'kv_val') end
             end
             assert(count == 2)",
        ),
        (
            "k_to_v_strengthens_keys",
            "t[1] = { 'now_strong_k' }
             mt = { __mode = 'k' }
             w = setmetatable({}, mt)
             keep_v = { 'kept_v' }
             w[t[1]] = keep_v",
            "t[1] = nil mt.__mode = 'v'",
            "local k, v = next(w)
             assert(k and k[1] == 'now_strong_k' and v == keep_v)",
        ),
        (
            "kv_to_k_strengthens_array_and_live_key_values",
            "t[1] = { 'now_strong_arr' }
             t[2] = { 'now_strong_ephem_v' }
             mt = { __mode = 'kv' }
             w = setmetatable({ t[1] }, mt)
             keep_k = { 'kept_k' }
             w[keep_k] = t[2]",
            "t[1] = nil t[2] = nil mt.__mode = 'k'",
            "assert(w[1] and w[1][1] == 'now_strong_arr')
             assert(w[keep_k] and w[keep_k][1] == 'now_strong_ephem_v')",
        ),
        (
            "v_to_k_switches_weakness_cleanly",
            "t[1] = { 'arr_now_strong' }
             t[2] = { 'val_now_strong' }
             mt = { __mode = 'v' }
             w = setmetatable({ t[1] }, mt)
             keep_k = { 'kept_k2' }
             w[keep_k] = t[2]",
            "t[1] = nil t[2] = nil mt.__mode = 'k'",
            "assert(w[1] and w[1][1] == 'arr_now_strong')
             assert(w[keep_k] and w[keep_k][1] == 'val_now_strong')",
        ),
        (
            "k_to_kv_weakens_values",
            "t[1] = { 'dead_v_after_weaken' }
             t[2] = { 'dead_v2' }
             mt = { __mode = 'k' }
             w = setmetatable({ t[1] }, mt)
             keep_k = { 'kept_k3' }
             w[keep_k] = t[2]",
            "t[1] = nil t[2] = nil mt.__mode = 'kv'",
            "assert(w[1] == nil or w[1][1] == 'dead_v_after_weaken')
             -- Next full collect must definitely clear both weak values.
             collectgarbage()
             assert(w[1] == nil and w[keep_k] == nil)",
        ),
        (
            "strong_to_kv_sound_then_collects_next_cycle",
            "w = { { 'was_strong' } }",
            "setmetatable(w, { __mode = 'kv' })",
            "if w[1] then assert(w[1][1] == 'was_strong') end
             collectgarbage()
             assert(w[1] == nil)",
        ),
    ];

    for (name, prepare, mutate, check) in cases {
        let mut lua = marking(prepare);
        let Value::Table(w_id) = lua.global("w").expect("w") else {
            panic!("{name}: w must be a table");
        };
        let w_local = w_id.to_local();
        // Right after `gc_start()`, `heap.partial` is `None`: trace `w` to Black first while `t` (100k items)
        // remains untouched so `Phase::Marking` stays active across `mutate`.
        let vm = lua.vm();
        assert!(vm.heap.partial.is_none());
        vm.trace(SlotVal::table(w_local));
        while vm.heap.partial.is_some() {
            vm.trace_gray(16).expect("finish tracing w");
        }
        assert!(
            vm.heap.tables.is_black(w_local),
            "{name}: w must be traced Black before mutation"
        );
        assert_eq!(
            vm.heap.phase,
            Phase::Marking,
            "{name}: still marking before mutate"
        );
        lua.exec("mutate", mutate.as_bytes())
            .unwrap_or_else(|e| panic!("{name}: mutate failed: {e}"));
        assert_eq!(
            lua.vm().heap.phase,
            Phase::Marking,
            "{name}: must still be in Phase::Marking right after mutate"
        );
        // Finish the in-progress marking+sweeping cycle first (where a UAF would manifest).
        while lua.vm().heap.phase != Phase::Idle {
            lua.vm()
                .gc_advance(usize::MAX)
                .unwrap_or_else(|e| panic!("{name}: finish cycle failed: {e:?}"));
        }
        lua.exec("check", check.as_bytes())
            .unwrap_or_else(|e| panic!("{name}: check failed: {e}"));
        // Run another full GC cycle to ensure heap invariants remain clean.
        lua.collect()
            .unwrap_or_else(|e| panic!("{name}: post collect failed: {e}"));
    }
}

/// Dead entries in weak tables (`"k"`, `"v"`, `"kv"`) are cleared atomically in `gc_end_marking` BEFORE
/// `Phase::Sweeping` begins, so neither Lua nor host APIs can ever observe a condemned object during sweeping.
#[test]
fn weak_table_entries_are_cleared_before_sweeping_so_no_condemned_object_is_readable() {
    let mut lua = fresh_gc_lua();
    lua.exec(
        "setup",
        b"wv = setmetatable({}, { __mode = 'v' })
          wk = setmetatable({}, { __mode = 'k' })
          wkv = setmetatable({}, { __mode = 'kv' })
          live_k = { tag = 'live_k' }
          live_v = { tag = 'live_v' }
          wv[1] = { tag = 'dead_v_arr' }
          wv.live = live_v
          wv.dead = { tag = 'dead_v_hash' }
          wk[live_k] = { tag = 'ephem_live_val' }
          wk[{ tag = 'dead_k' }] = { tag = 'dead_k_val' }
          wkv[live_k] = live_v
          wkv[1] = { tag = 'dead_kv_arr' }
          wkv[{ tag = 'dead_kv_k' }] = live_v
          wkv[live_k] = live_v",
    )
    .expect("setup");

    let wv = match lua.global("wv").expect("wv") {
        Value::Table(t) => t,
        other => panic!("expected table, got {other:?}"),
    };
    let wk = match lua.global("wk").expect("wk") {
        Value::Table(t) => t,
        other => panic!("expected table, got {other:?}"),
    };
    let wkv = match lua.global("wkv").expect("wkv") {
        Value::Table(t) => t,
        other => panic!("expected table, got {other:?}"),
    };

    // Enter Phase::Sweeping at SweepArena::Strings cursor 0 (NO dead objects have been freed yet!).
    enter_sweeping(&mut lua);

    // Host raw_get / raw_next MUST NOT see any dead/condemned entry even before Strings/Tables sweep!
    assert_eq!(
        lua.vm().raw_get(wv, Value::Number(1.0)).expect("wv[1]"),
        Value::Nil
    );
    assert_eq!(
        lua.vm().raw_get_field(wv, b"dead").expect("wv.dead"),
        Value::Nil
    );
    assert_ne!(
        lua.vm().raw_get_field(wv, b"live").expect("wv.live"),
        Value::Nil
    );
    assert_eq!(
        lua.vm().raw_get(wkv, Value::Number(1.0)).expect("wkv[1]"),
        Value::Nil
    );

    // Walk all entries via host raw_next during Phase::Sweeping and validate every returned handle is live!
    for (label, tbl, expected_len) in [("wv", wv, 1usize), ("wk", wk, 1), ("wkv", wkv, 1)] {
        let mut cursor = Value::Nil;
        let mut count = 0;
        while let Some((k, v)) = lua.vm().raw_next(tbl, cursor).expect("raw_next") {
            assert!(
                lua.vm().validate(k).is_ok(),
                "{label}: key returned during sweeping is condemned"
            );
            assert!(
                lua.vm().validate(v).is_ok(),
                "{label}: value returned during sweeping is condemned"
            );
            count += 1;
            cursor = k;
        }
        assert_eq!(count, expected_len, "{label}: only live entry remains");
    }

    // Lua reads during Phase::Sweeping (mid-sweep) also see clean cleared tables and can safely write new entries.
    lua.exec(
        "read_during_sweep",
        b"assert(wv[1] == nil and wv.dead == nil and wv.live.tag == 'live_v')
          assert(wk[live_k] and wk[live_k].tag == 'ephem_live_val')
          assert(wkv[1] == nil and wkv[live_k] == live_v)
          wv[2] = { tag = 'born_in_sweep' }
          assert(wv[2].tag == 'born_in_sweep')",
    )
    .expect("read and write during sweep");
    lua.collect().expect("clean finish");
}

/// Weak tables and ephemeron chains stopped by fuel at every single fuel boundary resume cleanly
/// across `GcStress::Off`, `GcStress::Incremental`, and `GcStress::Full`.
#[test]
fn ephemeron_and_weak_collection_stopped_by_fuel_anywhere_resumes_cleanly() {
    const WEAK_SCRIPT: &str = "
        live = {}
        wk = setmetatable({}, { __mode = 'k' })
        wv = setmetatable({}, { __mode = 'v' })
        wkv = setmetatable({}, { __mode = 'kv' })
        local prev = { 1 }
        live[1] = { 1, '1' }
        wk_head = prev
        for i = 2, 12 do
            local node = { i }
            wk[prev] = node
            prev = node
            wv[i] = { i }
            wkv[{ i }] = { i }
        end
        do
            local a, b = {}, {}
            wk[a] = b
            wk[b] = a
        end
        collectgarbage()
        assert(wk[wk_head] ~= nil)
    ";
    for (stress, stride) in [
        (GcStress::Off, 1),
        (GcStress::Incremental, 1),
        (GcStress::Full, 3),
    ] {
        resumes_after_every_fuel_stop(stress, WEAK_SCRIPT, stride);
    }
}

/// Reviving a `White` ephemeron key from an uncleared weak-value table into a strong table (triggering
/// `Heap::barrier` without setting `weak_dirty`) while `converge_ephemerons` is paused on fuel past `wk1`
/// must re-converge `wk1` before `clear_weak_tables` and `Phase::Sweeping` so `wk1[k]` never dangles.
#[test]
fn ephemeron_cursor_paused_by_fuel_must_reconverge_after_strong_table_write_barrier() {
    let mut lua = fresh_gc_lua();
    lua.exec(
        "setup",
        b"wk1 = setmetatable({}, { __mode = 'k' })
          wk2 = setmetatable({}, { __mode = 'k' })
          wv = setmetatable({}, { __mode = 'v' })
          strong = {}
          do
              local k = { tag = 'ephem_k' }
              local v = { tag = 'ephem_v' }
              wk1[k] = v
              wv[1] = k
          end
          for i = 1, 200 do
              wk2[{ i }] = { i }
          end",
    )
    .expect("setup");

    let vm = lua.vm();
    vm.gc_start().expect("gc_start");
    while !vm.trace_gray(64).expect("trace") {}
    assert_eq!(vm.heap.phase, Phase::Marking);
    assert_eq!(vm.heap.weak.keys.len(), 2);

    // Ensure wk1 is at index 0 and wk2 is at index 1 in discovery order.
    let wk1_id = match lua.global("wk1").expect("wk1") {
        Value::Table(t) => t.to_local(),
        _ => panic!("wk1"),
    };
    if lua.vm().heap.weak.keys[0] != wk1_id {
        lua.vm().heap.weak.keys.swap(0, 1);
    }

    // Pause converge_ephemerons inside wk2 (weak_index == 1).
    let mut paused_in_wk2 = false;
    for _ in 0..200 {
        let vm = lua.vm();
        vm.heap.fuel.left = 10;
        let _ = vm.gc_advance(usize::MAX);
        if vm.heap.phase == Phase::Marking {
            if let Some(cur) = vm.gc_ephemeron {
                if cur.weak_index == 1 {
                    paused_in_wk2 = true;
                    break;
                }
            }
        }
    }
    assert!(paused_in_wk2, "must pause converge_ephemerons in wk2");

    // Revive `k` from `wv[1]` directly into `strong` (as C-API / host callback does between GC steps:
    // triggers write barrier on strong table without setting weak_dirty!).
    let (wv, strong) = match (
        lua.global("wv").expect("wv"),
        lua.global("strong").expect("strong"),
    ) {
        (Value::Table(wv), Value::Table(strong)) => (wv, strong),
        _ => panic!("expected tables"),
    };
    lua.with_host_op(|vm| {
        let k = vm.raw_get_i(wv, 1)?;
        vm.raw_set_field(strong, b"rescued", k)?;
        Ok(())
    })
    .expect("revive into strong table");
    assert_eq!(
        lua.vm().heap.phase,
        Phase::Marking,
        "must remain in Phase::Marking across revive"
    );

    // Finish the cycle and access wk1[strong.rescued] — must not panic with UAF / dead handle!
    let vm = lua.vm();
    vm.heap.fuel.left = AMPLE;
    while vm.heap.phase != Phase::Idle {
        vm.gc_advance(usize::MAX).expect("finish cycle");
    }
    lua.exec(
        "verify",
        b"local v = wk1[strong.rescued]
          assert(v ~= nil and v.tag == 'ephem_v', tostring(v))",
    )
    .expect("revived ephemeron value must be traced and live");
    lua.collect().expect("post collect");
}

/// Reviving a `White` object referencing an undiscovered weak-key table into a strong table while
/// `clear_weak_tables` is paused in `weak.values` (list 1, past list 0) must re-run ephemeron
/// convergence and weak clearing for list 0 so the newly discovered weak table never retains dead entries.
#[test]
fn weak_clear_cursor_paused_by_fuel_must_reconverge_and_clear_revived_weak_table() {
    let mut lua = fresh_gc_lua();
    lua.exec(
        "setup",
        b"wk1 = setmetatable({}, { __mode = 'k' })
          wv = setmetatable({}, { __mode = 'v' })
          strong = {}
          for i = 1, 199 do
              wv[i] = { i }
          end
          do
              local inner_wk = setmetatable({}, { __mode = 'k' })
              inner_wk[{ tag = 'dead_inner_k' }] = { tag = 'dead_inner_v' }
              wv[200] = { inner = inner_wk }
          end",
    )
    .expect("setup");

    let vm = lua.vm();
    vm.gc_start().expect("gc_start");
    while !vm.trace_gray(64).expect("trace") {}
    assert_eq!(vm.heap.phase, Phase::Marking);

    // Advance gc_end_marking with small fuel until clear_weak_tables is paused in list 1 (`weak.values`)
    // before index 199 (`wv[200]`).
    let mut paused_in_wv = false;
    for _ in 0..200 {
        let vm = lua.vm();
        vm.heap.fuel.left = 10;
        let _ = vm.gc_advance(usize::MAX);
        if vm.heap.phase == Phase::Marking {
            if let Some(cur) = vm.gc_weak_clear {
                if cur.list == 1 && !cur.in_entries && cur.slot_index < 199 {
                    paused_in_wv = true;
                    break;
                }
            }
        }
    }
    assert!(
        paused_in_wv,
        "must pause clear_weak_tables inside weak.values before wv[200]"
    );

    // Revive holder + inner_wk into strong table (barrier grays holder; weak_dirty stays false).
    let (wv, strong) = match (
        lua.global("wv").expect("wv"),
        lua.global("strong").expect("strong"),
    ) {
        (Value::Table(wv), Value::Table(strong)) => (wv, strong),
        _ => panic!("expected tables"),
    };
    lua.with_host_op(|vm| {
        let holder = vm.raw_get_i(wv, 200)?;
        vm.raw_set_field(strong, b"rescued", holder)?;
        Ok(())
    })
    .expect("revive holder");
    assert_eq!(lua.vm().heap.phase, Phase::Marking);

    // Finish the GC cycle.
    let vm = lua.vm();
    vm.heap.fuel.left = AMPLE;
    while vm.heap.phase != Phase::Idle {
        vm.gc_advance(usize::MAX).expect("finish cycle");
    }

    // `inner_wk`'s dead entry must have been cleared before sweeping; reading it must not UAF/panic!
    lua.exec(
        "verify",
        b"local inner = strong.rescued.inner
          assert(type(inner) == 'table')
          local k, v = next(inner)
          assert(k == nil and v == nil, 'dead weak key must be cleared before sweeping')",
    )
    .expect("revived weak table must have dead entries cleared");
    lua.collect().expect("post collect");
}

/// Chained 1-entry ephemeron tables must accumulate `walked` across `trace_gray` calls rather than
/// resetting `walked = 0` on every link (which allowed O(N) ephemeron convergence for 0 fuel).
#[test]
fn converge_ephemerons_charges_fuel_across_chained_single_entry_tables() {
    let mut lua = fresh_gc_lua();
    lua.exec(
        "setup",
        b"chain_tables = {}
          local prev = {}
          head = prev
          for i = 1, 200 do
              local nxt = {}
              local e = setmetatable({}, { __mode = 'k' })
              e[prev] = nxt
              chain_tables[i] = e
              prev = nxt
          end",
    )
    .expect("setup");

    // Extract the exact ordered handles of chain_tables[1..=200].
    let chain_tbl = match lua.global("chain_tables").expect("chain_tables") {
        Value::Table(t) => t,
        _ => panic!("expected table"),
    };
    let ordered: Vec<_> = (1..=200i64)
        .map(|i| match lua.vm().raw_get_i(chain_tbl, i).expect("get") {
            Value::Table(t) => t.to_local(),
            _ => panic!("expected table"),
        })
        .collect();

    let vm = lua.vm();
    vm.gc_start().expect("gc_start");
    while !vm.trace_gray(64).expect("trace") {}
    assert_eq!(vm.heap.phase, Phase::Marking);
    assert_eq!(vm.heap.weak.keys.len(), 200);
    // Order weak.keys in forward chain order so every single 1-entry table triggers `newly_grayed = true`.
    vm.heap.weak.keys = ordered;

    // Give enough fuel for push_roots + ~56 ephemeron links (20 fuel total), far below 200 links.
    // With the `walked = 0` bug, all 200 links of pass 1 completed for 0 fuel!
    vm.heap.fuel.left = 20;
    let res = vm.gc_advance(usize::MAX);
    assert!(
        matches!(res, Err(crate::LuaError::Limit(Limit::FuelPerCall))),
        "200 chained 1-entry ephemeron tables must exhaust 20 fuel, got {res:?}"
    );
    let cur = vm
        .gc_ephemeron
        .expect("must still be in converge_ephemerons");
    assert!(
        cur.weak_index > 0 && cur.weak_index < 100,
        "20 fuel must stop pass 1 well before link 100 (walked=0 bypass ran all 200 links for 0 fuel!): cursor={cur:?}"
    );
}

/// `Heap::rekey` (`set_keys`) must remain 100% sound when weak tables exist across `Idle`, `Marking`,
/// paused `converge_ephemerons`, paused `clear_weak_tables`, and `Sweeping`, including weak-key tables
/// whose cleared entries were scrubbed to `SlotVal::Nil` keys.
#[test]
fn rekey_across_all_gc_phases_with_weak_tables_and_scrubbed_nil_keys() {
    let mut lua = fresh_gc_lua();
    lua.exec(
        "setup",
        b"wk = setmetatable({}, { __mode = 'k' })
          wv = setmetatable({}, { __mode = 'v' })
          wkv = setmetatable({}, { __mode = 'kv' })
          live_k = { tag = 'live_k' }
          live_v = { tag = 'live_v' }
          wk[live_k] = { tag = 'ephem_v' }
          wv.keep = live_v
          wkv[live_k] = live_v
          for i = 1, 200 do
              wk[{ i }] = { i }
              wv['dead_' .. i] = { i }
              wkv[{ i }] = { i }
          end",
    )
    .expect("setup");

    // 1. Collect once so `wk` and `wkv` hold scrubbed `SlotVal::Nil` keys, then rekey in Idle.
    lua.collect().expect("first collect");
    lua.set_keys(Keys {
        hash: [0x1111_2222_3333_4444, 0x5555_6666_7777_8888],
        random: 1,
    });
    // Add more weak entries so the next cycle exercises Marking, Ephemeron, WeakClear, and Sweeping.
    lua.exec(
        "refill",
        b"for i = 1, 150 do
              wk[{ i }] = { i }
              wv['dead2_' .. i] = { i }
          end",
    )
    .expect("refill");

    // 2. Rekey mid-Marking, mid-converge_ephemerons, mid-clear_weak_tables, and mid-Sweeping.
    let mut seed = 10u64;
    let mut saw_marking = false;
    let mut saw_ephemeron = false;
    let mut saw_weak_clear = false;
    let mut saw_sweeping = false;
    lua.vm().gc_start().expect("gc_start");
    for _ in 0..5000 {
        let vm = lua.vm();
        if vm.heap.phase == Phase::Idle {
            break;
        }
        if vm.heap.phase == Phase::Marking {
            saw_marking = true;
            if vm.gc_ephemeron.is_some() {
                saw_ephemeron = true;
            }
            if vm.gc_weak_clear.is_some() {
                saw_weak_clear = true;
            }
        } else if vm.heap.phase == Phase::Sweeping {
            saw_sweeping = true;
        }
        seed += 1;
        vm.set_keys(Keys {
            hash: [seed.wrapping_mul(0x9e37_79b9), seed ^ 0xa5a5_5a5a],
            random: seed,
        });
        vm.heap.fuel.left = 8;
        let _ = vm.gc_advance(16);
    }
    assert!(
        saw_marking && saw_ephemeron && saw_weak_clear && saw_sweeping,
        "must hit all phases: marking={saw_marking}, eph={saw_ephemeron}, clear={saw_weak_clear}, sweep={saw_sweeping}"
    );
    lua.vm().heap.fuel.left = AMPLE;
    lua.collect().expect("final collect");

    let out = lua
        .exec(
            "verify",
            b"assert(wk[live_k] and wk[live_k].tag == 'ephem_v')
              assert(wv.keep == live_v)
              assert(wkv[live_k] == live_v)
              local k1, v1 = next(wk)
              assert(k1 == live_k and v1.tag == 'ephem_v' and next(wk, k1) == nil)
              local k2, v2 = next(wv)
              assert(k2 == 'keep' and v2 == live_v and next(wv, k2) == nil)
              local k3, v3 = next(wkv)
              assert(k3 == live_k and v3 == live_v and next(wkv, k3) == nil)
              return true",
        )
        .expect("verify after rekey");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn host_unpin_and_call_callback_charge_scaled_fuel() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    let mut lua = fresh_gc_lua();
    {
        let vm = lua.vm();
        vm.heap.fuel.left = 10_000;
        let mut pinned = Vec::new();
        for i in 0..16 {
            let v = Value::Number(f64::from(i));
            vm.pin(v).expect("pin");
            pinned.push(v);
        }
        let before = vm.heap.fuel.left;
        let removed = vm.unpin(pinned[0]).expect("unpin");
        let spent = before - vm.heap.fuel.left;
        assert!(removed);
        assert_eq!(spent, 1 + 16 / 8);
    }

    let ret0 = lua
        .function("ret0", Arc::new(|vm, _| vm.results(&[])))
        .expect("ret0");
    let ret16 = lua
        .function("ret16", Arc::new(|vm, _| vm.results(&[Value::Nil; 16])))
        .expect("ret16");
    let measured = Arc::new(AtomicU64::new(0));
    let measure = {
        let measured = Arc::clone(&measured);
        lua.function(
            "measure",
            Arc::new(move |vm, args| {
                let target = vm.arg(args, 0);
                let before = vm.heap.fuel.left;
                let out = vm.call(target, &[])?;
                measured.store(before - vm.heap.fuel.left, Ordering::Relaxed);
                vm.results(&[Value::Number(out.len() as f64)])
            }),
        )
        .expect("measure")
    };
    lua.call(measure, &[ret0]).expect("call ret0");
    let cost0 = measured.load(Ordering::Relaxed);
    lua.call(measure, &[ret16]).expect("call ret16");
    let cost16 = measured.load(Ordering::Relaxed);
    // ret16 pays 16/VALUES_PER_FUEL in Vm::results plus (1 + 16/8) - (1 + 0/8) in Vm::call_callback.
    assert_eq!(
        cost16 - cost0,
        (16 / super::VALUES_PER_FUEL + 16 / 8) as u64
    );
}

#[test]
fn gc_point_respects_threshold_and_cap_boundaries() {
    let mut lua = fresh_gc_lua();
    lua.set_gc_stress(GcStress::Off);
    // Keep enough distinct live tables so one incremental GC_STEP cannot finish marking.
    lua.exec(
        "live_tables",
        b"live = {} for i = 1, 600 do live[i] = { i } end",
    )
    .expect("live_tables");
    lua.collect().expect("initial collect");

    let vm = lua.vm();
    vm.heap.fuel.left = 1 << 30;
    let slack = vm.heap.arena_slack();
    let cap = vm.heap.cap;
    assert!(vm.heap.total_memory() + 1024 < cap);

    // Below gc_threshold: stays Idle.
    vm.gc_requested = false;
    vm.heap.gc_alloc = 1024;
    vm.gc_threshold = 1025;
    vm.gc_point().expect("below threshold");
    assert_eq!(vm.heap.phase, Phase::Idle);

    // Exactly at gc_threshold (total still below cap): starts Marking and advances incrementally.
    vm.gc_threshold = 1024;
    vm.gc_point().expect("at threshold");
    assert_eq!(vm.heap.phase, Phase::Marking);

    // Total physical memory exactly at heap.cap: must stay incremental (not trigger gc_complete / gc_shrink).
    vm.gc_shrink = false;
    vm.heap.memory = cap - slack;
    assert_eq!(vm.heap.total_memory(), cap);
    vm.gc_point().expect("at exact cap");
    assert_eq!(vm.heap.phase, Phase::Marking);
    assert!(!vm.gc_shrink);

    // Total physical memory strictly past heap.cap: must complete the collection immediately.
    vm.heap.memory = cap - slack + 1;
    assert_eq!(vm.heap.total_memory(), cap + 1);
    vm.gc_point().expect("above cap");
    assert_eq!(vm.heap.phase, Phase::Idle);
}

#[test]
fn gc_point_defers_pending_finalizers_during_automatic_nested_collection() {
    for (stress, nested, requested, runs) in [
        (GcStress::Off, false, false, true),
        (GcStress::Off, true, false, false),
        (GcStress::Full, false, false, true),
        (GcStress::Full, true, false, false),
        (GcStress::Full, true, true, true),
    ] {
        let mut lua = fresh_gc_lua();
        lua.exec(
            "setup",
            b"local o = newproxy(true); getmetatable(o).__gc = function() end; o = nil",
        )
        .expect("setup");
        enter_sweeping(&mut lua);
        sweep_until_arena(&mut lua, super::SweepArena::Threads);
        let vm = lua.vm();
        assert_eq!(vm.heap.finalizers.len(), 1);
        vm.gc_stress = stress;
        vm.finalizer_depth = u32::from(nested);
        vm.gc_requested = requested;
        vm.gc_point().expect("collector point");
        assert_eq!(vm.heap.phase, Phase::Idle);
        assert_eq!(
            vm.heap.finalizers.is_empty(),
            runs,
            "stress={stress:?} nested={nested} requested={requested}"
        );
    }
}

#[test]
fn gc_push_roots_charges_fuel_for_all_root_sets() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut lua = fresh_gc_lua();
    lua.set_gc_stress(GcStress::Off);
    lua.collect().expect("initial collect");

    let checked = Arc::new(AtomicBool::new(false));
    let probe = {
        let checked = Arc::clone(&checked);
        lua.function(
            "probe",
            Arc::new(move |vm, _| {
                // Populate pinned, temp_roots, and root_slots with non-zero lengths alongside live stack & frames.
                let mut pins = Vec::new();
                for i in 0..8 {
                    let v = Value::Number(f64::from(i));
                    vm.pin(v)?;
                    pins.push(v);
                }
                for _ in 0..8 {
                    vm.temp_roots.push(SlotVal::NIL);
                }
                let mut roots = Vec::new();
                for i in 0..8 {
                    roots.push(vm.alloc_root(Value::Number(f64::from(i)))?);
                }
                assert!(vm.stack.len() >= 4);
                assert!(vm.frames.len() >= 8);
                assert_eq!(vm.pinned.len(), 8);
                assert_eq!(vm.temp_roots.len(), 8);
                assert_eq!(vm.root_slots.len(), 8);

                let expected_roots = vm.stack.len()
                    + vm.pinned.len()
                    + vm.temp_roots.len()
                    + vm.root_slots.len()
                    + 2 * vm.frames.len()
                    + vm.names.all().len()
                    + 5;
                let expected_fuel = expected_roots.div_ceil(super::GC_OBJECTS_PER_FUEL) as u64;

                let before = vm.heap.fuel.left;
                vm.gc_start()?;
                let spent = before - vm.heap.fuel.left;
                assert_eq!(spent, expected_fuel);

                // Clean up synthetic temp_roots, root_slots, and pins and finish GC cleanly.
                vm.temp_roots.clear();
                for id in roots {
                    vm.free_root(id);
                }
                for v in pins {
                    vm.unpin(v)?;
                }
                checked.store(true, Ordering::Relaxed);
                vm.results(&[Value::Number(0.0)])
            }),
        )
        .expect("probe")
    };
    lua.set_global("probe", probe).expect("set probe");
    lua.exec(
        "deep_roots",
        b"local function nest(n)
              local a, b = n, n + 1
              if n == 0 then return probe() end
              return nest(n - 1) + a - b
          end
          nest(8)",
    )
    .expect("deep_roots");
    assert!(checked.load(Ordering::Relaxed));
}

#[test]
fn gc_restarts_ephemerons_when_a_new_stack_root_is_marked_with_finalizers_pending() {
    let mut lua = fresh_gc_lua();
    lua.exec(
        "setup",
        br#"
        local proxy = newproxy(true)
        getmetatable(proxy).__gc = function() end
        proxy = nil
        keys = setmetatable({}, { __mode = "k" })
        "#,
    )
    .expect("setup");
    lua.vm()
        .gc_collect_without_finalizers()
        .expect("queue finalizer");
    lua.exec("entries", b"for i = 1, 500 do keys[{i}] = i end")
        .expect("weak entries");
    let late_root = lua.new_table().expect("initially unrooted table");

    let vm = lua.vm();
    assert_eq!(vm.heap.finalizers.len(), 1);
    vm.gc_start().expect("start marking");
    let previous = (0..1_000)
        .find_map(|_| {
            vm.heap.fuel.left = 26;
            assert!(matches!(
                vm.gc_advance(usize::MAX),
                Err(crate::LuaError::Limit(Limit::FuelPerCall))
            ));
            vm.gc_ephemeron.filter(|cursor| cursor.entry_index >= 64)
        })
        .expect("paused inside weak-key scan");
    assert!(vm.heap.gray.is_empty());
    assert!(!vm.heap.weak_dirty);
    let late_root = late_root.to_local();
    assert!(!vm.heap.tables.is_marked(late_root));

    // Stack stores are found by the root rescan even when no write barrier has run.
    vm.push(SlotVal::table(late_root)).expect("add stack root");
    let roots = vm.stack.len()
        + vm.pinned.len()
        + vm.temp_roots.len()
        + vm.root_slots.len()
        + vm.heap.finalizers.len()
        + 2 * vm.frames.len()
        + vm.names.all().len()
        + 5;
    vm.heap.fuel.left = roots.div_ceil(super::GC_OBJECTS_PER_FUEL) as u64 + 2;
    assert!(matches!(
        vm.gc_advance(usize::MAX),
        Err(crate::LuaError::Limit(Limit::FuelPerCall))
    ));
    let resumed = vm
        .gc_ephemeron
        .expect("paused after restarting the weak scan");
    assert!(
        resumed.entry_index < previous.entry_index,
        "weak scan must restart: {previous:?} -> {resumed:?}"
    );
}

#[test]
fn gc_is_traced_skips_already_marked_gray_entries_without_budget() {
    let mut lua = fresh_gc_lua();
    lua.set_gc_stress(GcStress::Off);
    lua.collect().expect("initial collect");

    let vm = lua.vm();
    vm.heap.fuel.left = 10_000;
    vm.gc_start().expect("gc_start");
    let globals = vm.globals;
    // Right after gc_start(), push_roots() marked globals Gray (not yet Black): zero budget must not skip it.
    assert!(vm.heap.tables.is_marked(globals));
    assert!(!vm.heap.tables.is_black(globals));
    vm.heap.gray.clear();
    vm.heap.partial = None;
    vm.heap.gray.push(SlotVal::table(globals));
    vm.heap.fuel.left = 0;
    let done = vm.trace_gray(0).expect("trace_gray(0) on Gray entry");
    assert!(!done);
    assert_eq!(vm.heap.gray.last(), Some(&SlotVal::table(globals)));

    // Once Black, already-traced and non-GC entries must drain as done with zero budget and zero fuel.
    assert!(vm.heap.tables.mark_black(globals));
    vm.heap.gray.push(SlotVal::number(1.0));
    let done = vm.trace_gray(0).expect("trace_gray(0) on Black entry");
    assert!(done);
    assert!(vm.heap.gray.last().is_none());
}

#[test]
fn gc_trace_and_trace_piece_account_exact_work() {
    use std::sync::Arc;

    let mut lua = fresh_gc_lua();
    lua.set_gc_stress(GcStress::Off);

    // Lua function with 0 upvalues and 0 constants, plus a closure factory with 2 captured upvalues.
    let f_empty = lua.load("empty_fn", b"return").expect("load empty");
    let factory = lua
        .exec(
            "upval_factory",
            b"local a, b = 1, 2
              return function() return a + b end, function() return a + b end",
        )
        .expect("factory");
    let (f_up1, f_up2) = (factory[0], factory[1]);
    let native_fn = lua
        .function("native0", Arc::new(|vm, _| vm.results(&[])))
        .expect("native0");
    let fresh_co = lua
        .exec("co", b"return coroutine.create(function() end)")
        .expect("co")[0];
    let big_co = lua
        .exec(
            "big_co",
            b"local co = coroutine.create(function()
                  local v01,v02,v03,v04,v05,v06,v07,v08 = 1,2,3,4,5,6,7,8
                  local v09,v10,v11,v12,v13,v14,v15,v16 = 1,2,3,4,5,6,7,8
                  local v17,v18,v19,v20,v21,v22,v23,v24 = 1,2,3,4,5,6,7,8
                  local v25,v26,v27,v28,v29,v30,v31,v32 = 1,2,3,4,5,6,7,8
                  local v33,v34,v35,v36,v37,v38,v39,v40 = 1,2,3,4,5,6,7,8
                  coroutine.yield()
                  return v01,v09,v17,v25,v33,v40
              end)
              coroutine.resume(co)
              return co",
        )
        .expect("big_co")[0];
    let cow_buffer = lua
        .exec(
            "cow_buffer",
            b"local b = require('string.buffer').new(); b:set('anchor'); return b",
        )
        .expect("buffer")[0];

    lua.pin(f_empty).expect("pin");
    lua.pin(f_up1).expect("pin");
    lua.pin(f_up2).expect("pin");
    lua.pin(native_fn).expect("pin");
    lua.pin(fresh_co).expect("pin");
    lua.pin(big_co).expect("pin");
    lua.pin(cow_buffer).expect("pin");
    lua.collect().expect("clean collect");

    let vm = lua.vm();
    vm.heap.fuel.left = 100_000;
    vm.gc_start().expect("gc_start");
    vm.heap.gray.clear();
    vm.heap.partial = None;
    assert_eq!(
        vm.trace(SlotVal::from_validated(cow_buffer)),
        2,
        "tracing a COW buffer visits the userdata and its string anchor"
    );

    // 1) Upvalue-free Lua function with 0 constants: 1 + 0 + (1 + 0) == 2.
    let Value::Function(empty_id) = f_empty else {
        panic!("expected function");
    };
    let empty_local = empty_id.to_local();
    let expected_consts = match vm.heap.functions.get(empty_local) {
        Function::Lua { proto, .. } => proto.constants.len(),
        _ => panic!("expected Lua function"),
    };
    assert_eq!(expected_consts, 0);
    assert_eq!(vm.trace(SlotVal::function(empty_local)), 2);

    // 2) Two closures sharing the same Proto with 2 upvalues:
    //    clone proto of f_up1 into a second closure via Function::Lua to test visited proto (trace_proto == 0).
    let Value::Function(up1_id) = f_up1 else {
        panic!("expected function");
    };
    let up1_local = up1_id.to_local();
    let (proto1, upvals1, env1) = match vm.heap.functions.get(up1_local) {
        Function::Lua {
            proto,
            upvalues,
            env,
        } => (proto.clone(), upvalues.clone(), *env),
        _ => panic!("expected Lua function"),
    };
    assert_eq!(upvals1.len(), 2);
    let work_first = vm.trace(SlotVal::function(up1_local));
    assert_eq!(work_first, 1 + 2 + 1 + proto1.constants.len());

    let sibling = vm
        .heap
        .new_lua_function(upvals1.len(), |_| Function::Lua {
            proto: proto1,
            upvalues: upvals1,
            env: env1,
        })
        .expect("sibling closure");
    // New closures allocated during Phase::Marking are born Gray (not Black), so trace() still traces them.
    assert!(!vm.heap.functions.is_black(sibling));
    // Proto already visited in this epoch (trace_proto == 0): must still return 1 + 2 = 3.
    assert_eq!(vm.trace(SlotVal::function(sibling)), 3);

    // 3) Native function with 0 upvalues: 1 + 0 == 1.
    let Value::Function(nat_id) = native_fn else {
        panic!("expected native function");
    };
    assert_eq!(vm.trace(SlotVal::function(nat_id.to_local())), 1);

    // 4) Fresh thread with 0 frames: 1 + 0 == 1.
    let Value::Thread(fresh_tid) = fresh_co else {
        panic!("expected thread");
    };
    assert_eq!(vm.trace(SlotVal::thread(fresh_tid.to_local())), 1);
    vm.heap.partial = None;

    // 5) Partial::Thread tracing must charge exact (end - from) work, not (end + from).
    let Value::Thread(big_tid) = big_co else {
        panic!("expected thread");
    };
    let big_local = big_tid.to_local();
    let stack_len = vm.heap.threads.get(big_local).stack.len();
    assert!(
        stack_len >= 40,
        "expected >= 40 stack slots, got {stack_len}"
    );
    vm.heap.partial = Some(Partial::Thread {
        id: big_local,
        stack: stack_len,
    });
    vm.heap.gray.clear();
    let before = vm.heap.fuel.left;
    let done = vm.trace_gray(16).expect("partial thread trace");
    let spent = before - vm.heap.fuel.left;
    assert!(!done);
    assert_eq!(spent, (16 / super::GC_OBJECTS_PER_FUEL) as u64);
}

#[test]
fn resizing_userdata_preserves_memory_during_partial_and_completed_sweeps() {
    let mut lua = fresh_gc_lua();
    let (first, second) = {
        let vm = lua.vm();
        let first = vm
            .heap
            .new_userdata_charged(Box::new(()), None, 20)
            .expect("first userdata");
        let second = vm
            .heap
            .new_userdata_charged(Box::new(()), None, 30)
            .expect("second userdata");
        (first, second)
    };
    for id in [first, second] {
        let value = lua.vm().to_value(SlotVal::userdata(id));
        lua.pin(value).expect("pin userdata");
    }
    lua.collect().expect("baseline with userdata");
    let baseline = lua.vm().heap.memory;

    enter_sweeping(&mut lua);
    sweep_until_arena(&mut lua, super::SweepArena::Userdata);
    let vm = lua.vm();
    vm.resize_userdata_bytes(first, 25)
        .expect("grow before sweep");
    assert_eq!(vm.heap.swept_delta, 0);

    vm.gc_advance(1).expect("sweep only the first userdata");
    let kept = vm.gc_kept;
    vm.resize_userdata_bytes(second, 35)
        .expect("grow userdata at the cursor");
    assert_eq!(vm.heap.swept_delta, 0);
    vm.resize_userdata_bytes(first, 29)
        .expect("grow userdata behind the cursor");
    assert_eq!(vm.heap.swept_delta, 4);
    vm.resize_userdata_bytes(first, 20)
        .expect("refund both newly charged and already counted bytes");
    assert_eq!(vm.heap.swept_delta, 0);
    assert_eq!(vm.gc_kept, kept - 5);

    sweep_until_arena(&mut lua, super::SweepArena::Threads);
    let vm = lua.vm();
    let kept = vm.gc_kept;
    vm.resize_userdata_bytes(second, 32)
        .expect("shrink after the userdata arena finishes");
    assert_eq!(vm.gc_kept, kept - 3);
    vm.resize_userdata_bytes(second, 36)
        .expect("grow after the userdata arena finishes");
    assert_eq!(vm.heap.swept_delta, 4);
    vm.gc_complete().expect("finish sweeping");
    assert_eq!(vm.heap.memory, baseline + 6);

    let before = vm.heap.memory;
    assert!(matches!(
        vm.resize_userdata_bytes(second, usize::MAX),
        Err(crate::LuaError::Limit(Limit::Memory))
    ));
    assert_eq!(vm.heap.memory, before);
    assert_eq!(vm.heap.userdata.get(second).bytes, 36);
}

#[test]
fn gc_sweep_and_arena_swept_account_userdata_intern_pinned_and_temp_roots_memory() {
    let mut lua = fresh_gc_lua();
    lua.set_gc_stress(GcStress::Off);
    lua.collect().expect("baseline collect");
    let base_mem = lua.vm().heap.memory;

    // Allocate a userdata with significant retained_bytes and pin it.
    let ud = lua
        .vm()
        .userdata(0u64, None, 4096)
        .expect("userdata with retained bytes");
    lua.pin(ud).expect("pin userdata");

    // Grow pinned and temp_roots capacities to non-zero values.
    for i in 0..64 {
        lua.pin(Value::Number(f64::from(i))).expect("pin num");
    }
    lua.vm().temp_roots.reserve(32);

    // Grow string intern table past initial 1024 entries, then drop those strings so it is shrinkable.
    lua.exec(
        "grow_intern",
        b"local t = {} for i = 1, 700 do t[i] = 'intern_shrink_' .. i end",
    )
    .expect("grow intern");
    assert!(lua.vm().heap.intern_size() > 1024);

    // Advance into Sweeping and sweep just past SweepArena::Strings to verify intern shrinks during Strings.
    enter_sweeping(&mut lua);
    {
        let vm = lua.vm();
        vm.heap.fuel.left = 1 << 30;
        while vm.gc_arena == super::SweepArena::Strings {
            vm.gc_advance(1).expect("sweep strings");
        }
        // String intern table must already be shrunk right after SweepArena::Strings (before Tables finishes).
        assert_eq!(vm.gc_arena, super::SweepArena::Tables);
        assert_eq!(vm.heap.intern_size(), 1024);
    }

    // Finish full collection and verify exact memory components.
    lua.collect().expect("final collect");
    let vm = lua.vm();
    let intern_bytes = vm.heap.intern_size() * crate::heap::INTERN_ENTRY;
    let pinned_bytes = vm.pinned.capacity() * crate::value::SLOT_BYTES;
    let temp_roots_bytes = vm.temp_roots.capacity() * crate::value::SLOT_BYTES;
    assert!(pinned_bytes >= 64 * crate::value::SLOT_BYTES);
    assert!(temp_roots_bytes >= 32 * crate::value::SLOT_BYTES);

    // Userdata adds (USERDATA_SIZE + 8 + 4096), never multiplies (48 * 4104 = 196_992).
    let expected_delta_min = 4096 + pinned_bytes + temp_roots_bytes;
    let expected_delta_max = expected_delta_min + 32_768;
    let actual_mem = vm.heap.memory;
    assert!(
        actual_mem >= base_mem + expected_delta_min,
        "memory {actual_mem} too small vs base {base_mem} + min delta {expected_delta_min}"
    );
    assert!(
        actual_mem <= base_mem + expected_delta_max,
        "memory {actual_mem} unexpectedly inflated vs base {base_mem} + max delta {expected_delta_max}"
    );
    // Specifically verify intern table storage (1024 * 8 = 8192, not 1024 / 8 = 128) is accounted.
    assert!(actual_mem > intern_bytes + pinned_bytes + temp_roots_bytes + 4096);

    // Exact differential check: double temp_roots capacity and verify collect() increases heap.memory by the exact delta.
    let mem_before = vm.heap.memory;
    let old_temp_cap = vm.temp_roots.capacity();
    let old_pinned_cap = vm.pinned.capacity();
    vm.temp_roots.reserve_exact(old_temp_cap * 2);
    let new_temp_cap = vm.temp_roots.capacity();
    assert!(new_temp_cap > old_temp_cap);
    lua.collect().expect("collect after temp_roots growth");
    let mem_after_temp = lua.vm().heap.memory;
    assert_eq!(
        mem_after_temp - mem_before,
        (new_temp_cap - old_temp_cap) * crate::value::SLOT_BYTES
    );

    // Exact differential check for pinned capacity.
    let vm = lua.vm();
    vm.pinned.reserve_exact(old_pinned_cap * 2);
    let new_pinned_cap = vm.pinned.capacity();
    assert!(new_pinned_cap > old_pinned_cap);
    lua.collect().expect("collect after pinned growth");
    let mem_after_pinned = lua.vm().heap.memory;
    assert_eq!(
        mem_after_pinned - mem_after_temp,
        (new_pinned_cap - old_pinned_cap) * crate::value::SLOT_BYTES
    );

    // Exact differential check for indexed root_slots capacity.
    let root_id = lua.vm().alloc_root(Value::Number(1.0)).expect("alloc root");
    lua.collect().expect("collect with root_slots");
    let mem_before_roots = lua.vm().heap.memory;
    let old_root_bytes = lua.vm().root_slots.bytes();
    let more_roots = (0..4)
        .map(|_| lua.vm().alloc_root(Value::Nil).expect("grow root slab"))
        .collect::<Vec<_>>();
    let new_root_bytes = lua.vm().root_slots.bytes();
    assert!(new_root_bytes > old_root_bytes);
    lua.collect().expect("collect after root_slots growth");
    assert_eq!(
        lua.vm().heap.memory - mem_before_roots,
        new_root_bytes - old_root_bytes
    );
    for id in more_roots {
        lua.vm().free_root(id);
    }
    lua.vm().free_root(root_id);

    // Crossing the string intern rehash threshold (1024 -> 2048 entries) with a single extra string adds
    // 1024 * INTERN_ENTRY = 8192 bytes (not 1024 / INTERN_ENTRY = 128 bytes).
    let mut probe_lua = fresh_gc_lua();
    probe_lua.set_gc_stress(GcStress::Off);
    let kept = probe_lua.vm().new_table().expect("kept table");
    probe_lua.pin(Value::Table(kept)).expect("pin kept table");
    let mut cross_at = 0usize;
    while probe_lua.vm().heap.intern_size() == 1024 {
        let s = probe_lua
            .vm()
            .new_string(format!("r{cross_at}").as_bytes())
            .expect("intern");
        probe_lua
            .vm()
            .raw_set(kept, Value::Number((cross_at + 1) as f64), s)
            .expect("store");
        cross_at += 1;
    }
    assert!(cross_at > 1);

    let mut exact_lua = fresh_gc_lua();
    exact_lua.set_gc_stress(GcStress::Off);
    let kept2 = exact_lua.vm().new_table().expect("kept2 table");
    exact_lua.pin(Value::Table(kept2)).expect("pin kept2");
    // Pre-size kept2's array so the final store does not grow the table.
    for i in 1..=(cross_at + 16) {
        exact_lua
            .vm()
            .raw_set(kept2, Value::Number(i as f64), Value::Boolean(true))
            .expect("presize");
    }
    for i in 0..(cross_at - 1) {
        let s = exact_lua
            .vm()
            .new_string(format!("r{i}").as_bytes())
            .expect("intern before");
        exact_lua
            .vm()
            .raw_set(kept2, Value::Number((i + 1) as f64), s)
            .expect("store before");
    }
    exact_lua.collect().expect("collect right before rehash");
    assert_eq!(exact_lua.vm().heap.intern_size(), 1024);
    let mem_before_rehash = exact_lua.vm().heap.memory;

    let trigger_name = format!("r{}", cross_at - 1);
    let trigger = exact_lua
        .vm()
        .new_string(trigger_name.as_bytes())
        .expect("intern trigger");
    exact_lua
        .vm()
        .raw_set(kept2, Value::Number(cross_at as f64), trigger)
        .expect("store trigger");
    exact_lua.collect().expect("collect right after rehash");
    assert_eq!(exact_lua.vm().heap.intern_size(), 2048);
    let mem_after_rehash = exact_lua.vm().heap.memory;
    let rehash_delta = mem_after_rehash - mem_before_rehash;
    // The 1-string rehash changes live memory by exactly STRING_OVERHEAD + trigger_name.len() + 1024 * INTERN_ENTRY.
    assert_eq!(
        rehash_delta,
        crate::heap::STRING_OVERHEAD + trigger_name.len() + 1024 * crate::heap::INTERN_ENTRY,
        "rehash delta {rehash_delta} must equal STRING_OVERHEAD + len + 1024 * INTERN_ENTRY"
    );
}

#[test]
fn gc_shrink_swept_arena_succeeds_at_exact_payable_fuel_boundary() {
    // Find a small number of pinned live tables (0..4) so shrinkable work == 3 (mod GC_OBJECTS_PER_FUEL),
    // allowing payable_work(0) == left * 4 + 3 == work exactly.
    let mut hit = false;
    for extra_live in 0..4usize {
        let mut lua = fresh_gc_lua();
        lua.set_gc_stress(GcStress::Off);
        for _ in 0..extra_live {
            let t = lua.vm().new_table().expect("live table");
            lua.pin(Value::Table(t)).expect("pin live table");
        }
        lua.exec(
            "many_tables",
            b"local t = {} for i = 1, 600 do t[i] = {} end",
        )
        .expect("allocate tables");
        enter_sweeping(&mut lua);
        sweep_until_arena(&mut lua, super::SweepArena::Tables);

        let vm = lua.vm();
        vm.heap.fuel.left = 1 << 30;
        let unswept = vm.heap.tables.unswept();
        vm.heap
            .tables
            .sweep(unswept, crate::table::Table::bytes, |_, _| ());
        vm.heap.refresh_arena_slack();
        assert!(vm.heap.tables.is_swept());
        let work = vm
            .heap
            .tables
            .reclaim_work(false)
            .expect("tables arena shrinkable");
        if work % super::GC_OBJECTS_PER_FUEL != super::GC_OBJECTS_PER_FUEL - 1 {
            continue;
        }
        // payable_work(0) == left * 4 + 3 == work exactly.
        vm.heap.fuel.left = (work / super::GC_OBJECTS_PER_FUEL) as u64;
        vm.gc_shrink = true;
        // Budget 0 runs gc_arena_swept(&mut walked) with walked == 0, then stops before sweeping Functions.
        vm.gc_advance(0).expect("gc_advance(0) at exact boundary");
        assert!(
            vm.heap.tables.reclaim_work(false).is_none(),
            "arena must shrink when work == payable_work(0)"
        );
        hit = true;
        break;
    }
    assert!(
        hit,
        "expected one extra_live in 0..4 to align work mod 4 == 3"
    );
}

#[test]
fn gc_end_sweep_enforces_exact_cap_and_transient_ceiling() {
    let mut lua = fresh_gc_lua();
    lua.set_gc_stress(GcStress::Off);
    lua.collect().expect("baseline");

    let run_end_sweep = |lua: &mut Lua, live: usize, transient: usize, strict: bool| {
        let vm = lua.vm();
        vm.heap.phase = Phase::Sweeping;
        vm.gc_arena = super::SweepArena::Done;
        vm.gc_kept = live;
        vm.gc_protos = 0;
        vm.heap.swept_delta = 0;
        vm.heap.transient = transient;
        vm.gc_strict_cap = strict;
        vm.heap.fuel.left = 10_000;
        let res = vm.gc_advance(1);
        vm.heap.transient = 0;
        res
    };

    let cap = lua.vm().heap.cap;
    let quarter = cap / 4;
    let slack = lua.vm().heap.arena_slack();
    assert!(quarter > slack + 4);
    let max_transient = quarter - slack;

    // 1) Strict live <= cap enforcement (both explicit and automatic cycles when no finalizers are pending):
    //    live == cap -> Ok, live == cap + 1 -> Err(Memory).
    assert!(run_end_sweep(&mut lua, cap, 0, true).is_ok());
    assert!(run_end_sweep(&mut lua, cap, 0, false).is_ok());
    assert!(matches!(
        run_end_sweep(&mut lua, cap + 1, 0, true),
        Err(crate::LuaError::Limit(Limit::Memory))
    ));
    assert!(matches!(
        run_end_sweep(&mut lua, cap + 1, 0, false),
        Err(crate::LuaError::Limit(Limit::Memory))
    ));

    // 2) live <= cap, live + arena_slack + transient == cap + cap / 4 -> Ok.
    assert!(run_end_sweep(&mut lua, cap, max_transient, true).is_ok());

    // 3) live <= cap, live + arena_slack + transient == cap + cap / 4 + 1 -> Err(Memory).
    assert!(matches!(
        run_end_sweep(&mut lua, cap, max_transient + 1, false),
        Err(crate::LuaError::Limit(Limit::Memory))
    ));
    assert!(matches!(
        run_end_sweep(&mut lua, cap, max_transient + 100, true),
        Err(crate::LuaError::Limit(Limit::Memory))
    ));
}

#[test]
fn gc_resumes_fuel_sliced_finalizer_separation_and_commit_in_lifo_order() {
    // Repeated fuel-sliced resumption inside `gc_end_marking` across SeparateFinalizers,
    //    CommitFinalizers, RemarkFinalizers, and ClearWeak (step_fuel must exceed peak `push_roots` cost).
    for step_fuel in [26u64, 27, 30, 40] {
        let mut lua = fresh_gc_lua();
        lua.set_gc_stress(GcStress::Off);
        lua.exec(
            "setup",
            br#"
            fin_log = {}
            wk = setmetatable({}, { __mode = "k" })
            wv = setmetatable({}, { __mode = "v" })
            local base = newproxy(true)
            -- Make `base`'s metatable hold a table referencing all proxies (like lua-5.1-tests/gc.lua:213)
            -- so premature rooting mid-separation would incorrectly prevent earlier proxies from finalizing!
            local all = {}
            getmetatable(base).all = all
            getmetatable(base).__gc = function(o)
                local id = wk[o]
                assert(id ~= nil, "wk[o] missing for finalized userdata")
                assert(wv[id] == nil, "wv[id] must be cleared before __gc")
                fin_log[#fin_log + 1] = id
            end
            for i = 1, 60 do
                local p = newproxy(base)
                wk[p] = i
                wv[i] = p
                all[p] = i
                -- Interleave non-finalizable proxies too.
                local _ = newproxy(false)
            end
            wk[base] = 0
            wv[0] = base
            all[base] = 0
            all, base = nil
            "#,
        )
        .expect("setup");

        // Start a collection and advance with tiny fuel slices so `gc_end_marking` pauses repeatedly
        // across Mark, SeparateFinalizers, CommitFinalizers, RemarkFinalizers, and ClearWeak.
        let vm = lua.vm();
        vm.heap.fuel.left = 10_000;
        vm.gc_start().expect("gc_start");
        let mut saw_separate = false;
        let mut saw_commit = false;
        let mut saw_remark_or_clear = false;
        let mut ticks = 0usize;
        while vm.heap.phase != Phase::Idle {
            ticks += 1;
            assert!(ticks < 20_000, "step_fuel={step_fuel} stalled");
            vm.heap.fuel.left = step_fuel;
            match vm.gc_advance(usize::MAX) {
                Ok(()) => {}
                Err(crate::LuaError::Limit(Limit::FuelPerCall)) => match vm.gc_atomic_stage {
                    super::AtomicStage::SeparateFinalizers { .. } => saw_separate = true,
                    super::AtomicStage::CommitFinalizers { .. } => saw_commit = true,
                    super::AtomicStage::RemarkFinalizers { .. } | super::AtomicStage::ClearWeak => {
                        saw_remark_or_clear = true;
                    }
                    super::AtomicStage::Mark => {}
                },
                Err(other) => panic!("unexpected error: {other:?}"),
            }
        }
        assert!(
            step_fuel > 27 || saw_separate,
            "step_fuel={step_fuel} should pause inside SeparateFinalizers"
        );
        assert!(
            step_fuel > 26 || saw_commit,
            "step_fuel={step_fuel} should pause inside CommitFinalizers"
        );
        assert!(
            step_fuel > 27 || saw_remark_or_clear,
            "step_fuel={step_fuel} should pause inside RemarkFinalizers/ClearWeak"
        );
        assert_eq!(vm.heap.finalizers.len(), 61, "all 61 proxies separated");

        // Now run the pending finalizers and verify exact LIFO order [60, 59, ..., 1, 0].
        lua.run_finalizers().expect("run_finalizers");
        assert_eq!(lua.vm().heap.finalizers.len(), 0);
        assert_eq!(lua.vm().heap.finalizers.bytes(), 0);
        assert_eq!(lua.vm().heap.staged_finalizers.bytes(), 0);

        let out = lua
            .exec("check", b"return table.concat(fin_log, ',')")
            .expect("check");
        let expected: String = (0..=60)
            .rev()
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            lua.bytes(out[0]),
            Some(expected.as_bytes()),
            "step_fuel={step_fuel}"
        );

        // Next collect clears wk entries completely.
        lua.collect().expect("second collect");
        let empty = lua.exec("wk_empty", b"return next(wk) == nil").expect("wk");
        assert_eq!(empty, vec![Value::Boolean(true)]);
    }
}

#[test]
fn finalizer_collection_stopped_by_fuel_anywhere_resumes_cleanly() {
    // Stop at every fuel boundary during a script with finalizers, weak tables, and ephemerons.
    const FIN_SCRIPT: &str = "
        local log = {}
        local wk = setmetatable({}, { __mode = 'k' })
        local wv = setmetatable({}, { __mode = 'v' })
        local function make_batch()
            local base = newproxy(true)
            getmetatable(base).__gc = function(o)
                local id = wk[o]
                if id ~= nil then
                    assert(wv[id] == nil)
                    log[#log + 1] = id
                end
            end
            local batch = {}
            for i = 1, 10 do
                local p = newproxy(base)
                wk[p] = i
                wv[i] = p
                batch[i] = p
            end
            wk[base] = 0
            wv[0] = base
            batch[11] = base
            return batch
        end
        local batch = make_batch()
        batch = nil
        collectgarbage()
        assert(#log == 11 and log[1] == 10 and log[11] == 0)
        collectgarbage()
        assert(next(wk) == nil)
    ";
    for (stress, stride) in [
        (GcStress::Off, 1),
        (GcStress::Incremental, 1),
        (GcStress::Full, 5),
    ] {
        resumes_after_every_fuel_stop(stress, FIN_SCRIPT, stride);
    }
}

#[test]
fn intrusive_unfinalized_userdata_list_stays_consistent_across_sweeps_separations_and_shrinks() {
    let mut lua = fresh_gc_lua();
    lua.set_gc_stress(GcStress::Off);
    lua.exec(
        "churn",
        br#"
        finalized = 0
        local keep = {}
        local base = newproxy(true)
        getmetatable(base).__gc = function() finalized = finalized + 1 end
        for round = 1, 6 do
            for i = 1, 80 do
                if i % 3 == 0 then
                    local p = newproxy(base)
                    if i % 6 == 0 then keep[#keep + 1] = p end
                else
                    local q = newproxy(false)
                    if i % 4 == 0 then keep[#keep + 1] = q end
                end
            end
            collectgarbage()
        end
        -- Drop half of `keep` and collect to trigger Arena::shrink() on userdata.
        for i = 1, #keep, 2 do keep[i] = nil end
        collectgarbage()
        collectgarbage()
        keep = nil
        base = nil
        collectgarbage()
        collectgarbage()
        "#,
    )
    .expect("churn");

    let vm = lua.vm();
    assert_eq!(
        vm.heap.udata_head, None,
        "all unfinalized userdata must have been unlinked"
    );
    assert_eq!(vm.heap.userdata.live(), 0, "all userdata slots freed");
    assert_eq!(vm.heap.finalizers.len(), 0);
    assert_eq!(vm.heap.finalizers.bytes(), 0);
    // 6 rounds * floor(80 / 3) = 6 * 26 = 156 proxies + 1 base = 157 finalized.
    let count = lua.exec("count", b"return finalized").expect("count");
    assert_eq!(count, vec![Value::Number(157.0)]);
}

#[test]
fn close_finalizers_flushes_incremental_sweep_between_passes_without_uaf() {
    let mut lua = fresh_gc_lua();
    lua.set_gc_stress(GcStress::Off);

    // Host helper callable from a close finalizer that advances an incremental GC cycle into
    // `Phase::Sweeping` paused BEFORE `SweepArena::Userdata`, simulating what `GcStress::Incremental`
    // or memory-threshold GC triggers naturally inside a pass-1 close finalizer.
    let pause_in_sweep = lua
        .function(
            "pause_in_sweep",
            std::sync::Arc::new(|vm, _args| {
                assert_eq!(vm.heap.phase, Phase::Idle);
                vm.gc_start()?;
                while vm.heap.phase == Phase::Marking {
                    vm.gc_advance(64)?;
                }
                assert_eq!(vm.heap.phase, Phase::Sweeping);
                assert_eq!(vm.gc_arena, super::SweepArena::Strings);
                Ok(0)
            }),
        )
        .expect("pause_in_sweep");
    lua.set_global("pause_in_sweep", pause_in_sweep)
        .expect("set pause_in_sweep");

    let finish_sweep = lua
        .function(
            "finish_sweep",
            std::sync::Arc::new(|vm, _args| {
                if vm.heap.phase != Phase::Idle {
                    vm.gc_complete()?;
                }
                Ok(0)
            }),
        )
        .expect("finish_sweep");
    lua.set_global("finish_sweep", finish_sweep)
        .expect("set finish_sweep");

    lua.exec(
        "setup",
        br#"
        closer_ran = 0
        late_ran = 0
        -- Populate >2000 strings so `Phase::Sweeping` remains inside `SweepArena::Strings`
        -- (before `SweepArena::Userdata`) across the remaining instructions of `closer.__gc`.
        big = {}
        for i = 1, 2000 do big[i] = "pad_string_" .. i end
        -- Create a shared metatable with NO `__gc` yet and several unreachable proxies using it.
        local seed = newproxy(true)
        local late_mt = getmetatable(seed)
        do
            local dead1 = newproxy(seed)
            local dead2 = newproxy(seed)
            local dead3 = newproxy(seed)
            dead1, dead2, dead3 = nil
        end
        seed = nil

        -- Keep a newer proxy alive until `Lua::close()`. Its pass-1 finalizer pauses GC in
        -- `Phase::Sweeping` (before `SweepArena::Userdata`) where `dead1..3` are condemned `White`,
        -- and THEN attaches `late_mt.__gc`. If pass 2 separated condemned `White` userdata without
        -- finishing the in-progress sweep first, `finish_sweep()` inside `late_mt.__gc` would free
        -- `o` while `o` is live on the stack and `tostring(o)` would panic!
        closer = newproxy(true)
        getmetatable(closer).__gc = function()
            pause_in_sweep()
            late_mt.__gc = function(o)
                finish_sweep()
                assert(type(tostring(o)) == "string")
                late_ran = late_ran + 1
            end
            closer_ran = 1
        end
        "#,
    )
    .expect("setup");

    lua.close()
        .expect("Lua::close must flush in-progress GC before next pass");
    // The condemned proxies were already dead and swept cleanly at the start of pass 2 (never
    // resurrected as White handles into `finalizers`).
    let check = lua
        .exec("check", b"return closer_ran, late_ran")
        .expect("check");
    assert_eq!(check, vec![Value::Number(1.0), Value::Number(0.0)]);
    assert_eq!(lua.vm().heap.phase, Phase::Idle);
}

fn pause_gc_marking(lua: &mut Lua, stop: impl Fn(super::AtomicStage) -> bool) -> bool {
    let vm = lua.vm();
    vm.heap.fuel.left = 10_000;
    vm.gc_start().expect("gc_start");
    for _ in 0..20_000 {
        if vm.heap.phase != Phase::Marking {
            break;
        }
        vm.heap.fuel.left = 26;
        match vm.gc_advance(usize::MAX) {
            Ok(()) => {}
            Err(crate::LuaError::Limit(Limit::FuelPerCall)) => {
                if stop(vm.gc_atomic_stage) {
                    return true;
                }
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    false
}

#[test]
fn attaching_gc_metamethod_while_paused_mid_atomic_stage_does_not_drop_finalizers() {
    for target_stage in ["separate", "commit", "clear_weak"] {
        let mut lua = fresh_gc_lua();
        lua.set_gc_stress(GcStress::Off);
        lua.exec(
            "setup",
            br#"
            fin_count = 0
            black_fn = function() fin_count = fin_count + 1 end
            local seed = newproxy(true)
            late_mt = getmetatable(seed)
            -- Dead proxies with no `__gc` yet on `late_mt`, interleaved with active finalizers
            -- and weak tables so SeparateFinalizers and ClearWeak both have work to pause on.
            wk = setmetatable({}, { __mode = "k" })
            wv = setmetatable({}, { __mode = "v" })
            for i = 1, 120 do
                local t = { i }
                wk[t] = i
                wv[i] = t
            end
            for i = 1, 40 do
                local _ = newproxy(seed)
            end
            seed = nil
            local active = newproxy(true)
            getmetatable(active).__gc = function() end
            for i = 1, 60 do
                local _ = newproxy(active)
            end
            active = nil
            "#,
        )
        .expect("setup");

        let late_mt = match lua.global("late_mt").expect("late_mt") {
            Value::Table(t) => t,
            other => panic!("expected table, got {other:?}"),
        };
        let black_fn = lua.global("black_fn").expect("black_fn");
        let gc_key = lua.string(b"__gc").expect("gc_key");

        let paused = pause_gc_marking(&mut lua, |stage| match target_stage {
            "separate" => matches!(stage, super::AtomicStage::SeparateFinalizers { .. }),
            "commit" => matches!(stage, super::AtomicStage::CommitFinalizers { .. }),
            "clear_weak" => stage == super::AtomicStage::ClearWeak,
            _ => unreachable!(),
        });
        assert!(paused, "failed to pause inside {target_stage}");

        // Attach an already-Black function to `late_mt.__gc` WITHOUT pushing any new roots or
        // graying any White object.
        lua.raw_set_unmetered(late_mt, gc_key, black_fn)
            .expect("attach __gc");

        // Finish marking + sweeping and run pending finalizers.
        {
            let vm = lua.vm();
            vm.heap.fuel.left = 100_000;
            vm.gc_complete().expect("gc_complete");
        }
        lua.run_finalizers().expect("run_finalizers");

        let count = lua.exec("check", b"return fin_count").expect("check");
        assert_eq!(
            count,
            vec![Value::Number(41.0)],
            "all 41 dead proxies (seed + 40) sharing late_mt must finalize after attaching __gc mid-{target_stage}"
        );
    }
}

#[test]
fn gc_commit_respects_userdata_metatable_attachment_and_metamethod_removal() {
    for attach in [true, false] {
        let mut lua = fresh_gc_lua();
        let targets = lua
            .exec(
                "setup",
                br#"
                late_count = 0
                late_meta = { __gc = function() late_count = late_count + 1 end }
                late_keys = setmetatable({}, { __mode = "k" })
                local target = newproxy(false)
                late_keys[target] = true
                local active = newproxy(true)
                getmetatable(active).__gc = function() end
                for i = 1, 60 do local _ = newproxy(active) end
                return target
                "#,
            )
            .expect("setup");
        let target = targets[0];
        let Value::Table(meta) = lua.global("late_meta").expect("metatable") else {
            panic!("expected a table");
        };
        let key = lua.string(b"__gc").expect("key");
        if !attach {
            lua.vm()
                .set_value_metatable(target, Some(meta))
                .expect("make the target initially finalizable");
        }
        assert!(pause_gc_marking(&mut lua, |stage| matches!(
            stage,
            super::AtomicStage::CommitFinalizers { .. }
        )));
        let vm = lua.vm();
        vm.heap.fuel.left = 100_000;
        if attach {
            vm.set_value_metatable(target, Some(meta))
                .expect("attach the already marked metatable to the target");
        } else {
            vm.raw_set(meta, key, Value::Nil)
                .expect("remove the staged target's metamethod");
        }
        vm.gc_complete().expect("finish collection");
        lua.run_finalizers().expect("run finalizers");
        let result = lua
            .exec("check", b"return late_count, next(late_keys) == nil")
            .expect("check finalizer and weak key");
        assert_eq!(
            result,
            [
                Value::Number(if attach { 1.0 } else { 0.0 }),
                Value::Boolean(!attach)
            ]
        );
    }
}

#[test]
fn gc_skips_separate_finalizers_when_no_gc_metamethod_exists_and_handles_late_attachment() {
    let mut lua = fresh_gc_lua();
    lua.set_gc_stress(GcStress::Off);

    // 1. Allocate 500 live userdata without ever writing `"__gc"` to any table.
    lua.exec(
        "alloc_ud",
        br#"
        live_proxies = {}
        local seed = newproxy(true)
        late_mt = getmetatable(seed)
        live_proxies[1] = seed
        for i = 2, 500 do
            live_proxies[i] = newproxy(seed)
        end
        "#,
    )
    .expect("alloc_ud");
    assert!(
        !lua.vm().heap.has_any_gc,
        "has_any_gc must stay false until a non-nil __gc field is written"
    );

    // Complete a metered collection and verify `SeparateFinalizers` was skipped (zero extra fuel).
    let fuel_without_gc = {
        let vm = lua.vm();
        vm.heap.fuel.left = 100_000;
        vm.gc_start().expect("gc_start");
        while vm.heap.phase != Phase::Idle {
            assert!(
                !matches!(
                    vm.gc_atomic_stage,
                    super::AtomicStage::SeparateFinalizers { .. }
                ),
                "SeparateFinalizers must be skipped when has_any_gc is false"
            );
            vm.gc_advance(usize::MAX).expect("gc_advance");
        }
        100_000 - vm.heap.fuel.left
    };

    // 2. Late-attach `late_mt.__gc` after those 500 userdata were already created: `has_any_gc`
    //    flips to true and dropping `live_proxies` finalizes all 500 in reverse creation order.
    lua.exec(
        "attach_late",
        br#"
        late_count = 0
        late_mt.__gc = function() late_count = late_count + 1 end
        "#,
    )
    .expect("attach_late");
    assert!(lua.vm().heap.has_any_gc);

    let fuel_with_gc = {
        let vm = lua.vm();
        vm.heap.fuel.left = 100_000;
        vm.gc_start().expect("gc_start");
        vm.gc_complete().expect("gc_complete");
        100_000 - vm.heap.fuel.left
    };
    // Walking 500 live userdata in `SeparateFinalizers` costs 500/4 = 125 collector fuel units.
    assert!(
        fuel_with_gc >= fuel_without_gc + 100,
        "fast path must save SeparateFinalizers walk fuel (without={fuel_without_gc}, with={fuel_with_gc})"
    );
    assert!(
        fuel_with_gc <= fuel_without_gc + 160,
        "marking live userdata must not stage them for a second pass (without={fuel_without_gc}, with={fuel_with_gc})"
    );

    lua.exec("drop_all", b"live_proxies = nil; collectgarbage()")
        .expect("drop_all");
    let count = lua.exec("check", b"return late_count").expect("check");
    assert_eq!(count, vec![Value::Number(500.0)]);
}

#[test]
fn queued_finalizers_wait_for_sweeping_and_then_run_one_at_a_time() {
    use std::sync::{Arc, Mutex};

    let mut lua = fresh_gc_lua();
    let log = Arc::new(Mutex::new(Vec::new()));
    let callback_log = Arc::clone(&log);
    let callback = lua
        .function(
            "record",
            Arc::new(move |vm, args| {
                let value = vm.arg(args, 0);
                let id = *vm.userdata_ref::<u32>(value).expect("queued payload");
                callback_log.lock().unwrap().push(id);
                Ok(0)
            }),
        )
        .expect("callback");
    let metatable = lua.new_table().expect("metatable");
    let gc_key = lua.string(b"__gc").expect("key");
    lua.raw_set_unmetered(metatable, gc_key, callback)
        .expect("metamethod");
    let userdata = [1_u32, 2].map(|id| {
        lua.userdata(Box::new(id), Some(metatable))
            .expect("userdata")
    });
    for value in userdata {
        lua.pin(value).expect("pin userdata");
    }
    lua.collect().expect("baseline with the same live objects");
    let memory_before_queue = lua.vm().heap.memory;
    for value in userdata {
        assert!(lua.unpin(value).expect("unpin userdata"));
    }

    enter_sweeping(&mut lua);
    let vm = lua.vm();
    assert_eq!(vm.heap.finalizers.len(), 2);
    assert!(!vm.run_one_pending_finalizer().expect("defer during sweep"));
    vm.run_pending_finalizers().expect("also defer full drain");
    assert!(log.lock().unwrap().is_empty());
    vm.gc_complete().expect("finish sweeping");
    vm.gc_collect_without_finalizers()
        .expect("pending userdata stay rooted on another sweep");
    assert_eq!(
        vm.heap.memory,
        memory_before_queue + vm.heap.finalizers.bytes(),
        "the pending queue adds its capacity to the live footprint"
    );

    assert!(!vm.run_one_pending_finalizer().expect("first finalizer"));
    assert_eq!(*log.lock().unwrap(), [2]);
    assert!(vm.run_one_pending_finalizer().expect("second finalizer"));
    assert_eq!(*log.lock().unwrap(), [2, 1]);
    assert!(vm.run_one_pending_finalizer().expect("queue is empty"));
    assert_eq!(*log.lock().unwrap(), [2, 1]);
    assert_eq!(vm.heap.finalizers.bytes(), 0);
}

#[test]
fn gc_noncallable_finalizer_restores_stack_without_creating_frames() {
    let mut lua = fresh_gc_lua();
    lua.exec(
        "setup",
        b"local o = newproxy(true); getmetatable(o).__gc = false; o = nil",
    )
    .expect("setup");
    let vm = lua.vm();
    vm.gc_collect_without_finalizers().expect("queue finalizer");
    vm.push(SlotVal::TRUE).expect("sentinel");
    vm.top = 1;
    let err = vm.run_finalizers().expect_err("noncallable finalizer");
    let crate::LuaError::Runtime(thrown) = err else {
        panic!("expected runtime error, got {err:?}");
    };
    let message =
        std::str::from_utf8(vm.bytes(thrown.value).expect("error string")).expect("UTF-8");
    assert!(message.contains("attempt to call"), "{message}");
    assert_eq!(vm.stack.as_slice(), [SlotVal::TRUE]);
    assert_eq!(vm.top, 1);
    assert!(vm.frames.is_empty());
}

#[test]
fn gc_shrinks_an_empty_finalizer_queue_when_a_finalizer_starts_a_sweep() {
    use std::sync::Arc;

    let mut lua = fresh_gc_lua();
    let metatable = lua.new_table().expect("metatable");
    let key = lua.string(b"__gc").expect("key");
    let callback = lua
        .function(
            "start_sweep",
            Arc::new(|vm, _args| {
                vm.gc_start()?;
                vm.gc_advance(usize::MAX)?;
                assert_eq!(vm.heap.phase, Phase::Sweeping);
                Ok(0)
            }),
        )
        .expect("callback");
    lua.raw_set_unmetered(metatable, key, callback)
        .expect("metamethod");
    lua.userdata(Box::new(()), Some(metatable))
        .expect("userdata");

    let vm = lua.vm();
    vm.gc_collect_without_finalizers().expect("queue userdata");
    let queue_bytes = vm.heap.finalizers.bytes();
    assert!(queue_bytes > 0);
    assert!(vm.run_one_pending_finalizer().expect("invoke finalizer"));
    assert_eq!(vm.heap.phase, Phase::Sweeping);
    assert_eq!(vm.heap.finalizers.bytes(), queue_bytes);

    vm.gc_complete().expect("finish non-shrinking sweep");
    assert_eq!(vm.heap.finalizers.bytes(), queue_bytes);
    vm.gc_collect_without_finalizers().expect("shrinking sweep");
    assert_eq!(vm.heap.finalizers.bytes(), 0);
}

#[test]
fn gc_finalizer_entry_limits_leave_the_userdata_queued_until_retry() {
    use std::sync::Arc;

    let mut lua = fresh_gc_lua();
    let metatable = lua.new_table().expect("metatable");
    let key = lua.string(b"__gc").expect("key");
    let callback = lua
        .function("finalize", Arc::new(|_vm, _args| Ok(0)))
        .expect("callback");
    lua.raw_set_unmetered(metatable, key, callback)
        .expect("metamethod");
    lua.userdata(Box::new(()), Some(metatable))
        .expect("userdata");

    let vm = lua.vm();
    vm.gc_collect_without_finalizers().expect("queue userdata");
    assert_eq!(vm.heap.finalizers.len(), 1);
    let fuel = vm.heap.fuel.left;
    vm.heap.fuel.left = 3;
    assert!(matches!(
        vm.run_one_pending_finalizer(),
        Err(crate::LuaError::Limit(Limit::FuelPerCall))
    ));
    assert_eq!(vm.heap.finalizers.len(), 1);

    vm.heap.fuel.left = fuel;
    assert_eq!(vm.stack.capacity(), 0, "the callback needs stack growth");
    vm.heap.transient = vm.heap.ceiling() - vm.heap.memory;
    assert!(matches!(
        vm.run_one_pending_finalizer(),
        Err(crate::LuaError::Limit(Limit::Memory))
    ));
    assert_eq!(vm.heap.finalizers.len(), 1);
    assert_eq!(vm.stack.capacity(), 0);

    vm.heap.transient = 0;
    assert!(vm.run_one_pending_finalizer().expect("retry finalizer"));
    assert!(vm.heap.finalizers.is_empty());
}

#[test]
fn finalizer_guard_clamps_only_unmetered_calls_and_restores_fuel() {
    use std::sync::{Arc, Mutex};

    for unmetered in [false, true] {
        let mut lua = fresh_gc_lua();
        let observations = Arc::new(Mutex::new(Vec::new()));
        let callback_observations = Arc::clone(&observations);
        let callback = lua
            .function(
                "observe_fuel",
                Arc::new(move |vm, _args| {
                    callback_observations.lock().unwrap().push((
                        vm.heap.fuel.left,
                        vm.heap.fuel.limit,
                        vm.finalizer_depth,
                    ));
                    Ok(0)
                }),
            )
            .expect("callback");
        lua.set_global("observe_fuel", callback).expect("global");
        lua.exec(
            "setup",
            b"local p = newproxy(true); getmetatable(p).__gc = observe_fuel; p = nil",
        )
        .expect("setup");

        let vm = lua.vm();
        vm.heap.fuel.left = 10_000;
        vm.heap.fuel.limit = Limit::FuelPerTick;
        vm.gc_collect_without_finalizers().expect("queue finalizer");
        let budget = vm.heap.fuel.left;
        let (script_budget, script_limit) = vm.active_call_fuel();
        if unmetered {
            vm.unmetered(|vm| {
                vm.run_pending_finalizers().expect("unmetered drain");
                assert_eq!(vm.heap.fuel.left, u64::MAX);
                assert_eq!(vm.heap.fuel.limit, Limit::FuelPerTick);
            });
            assert_eq!(vm.heap.fuel.left, budget);
        } else {
            vm.run_pending_finalizers().expect("metered drain");
            assert!(vm.heap.fuel.left < budget);
        }

        let log = observations.lock().unwrap();
        let [(remaining, limit, depth)] = log.as_slice() else {
            panic!("expected one finalizer, got {log:?}");
        };
        assert_eq!(*depth, 1);
        assert_eq!(vm.finalizer_depth, 0);
        if unmetered {
            assert_eq!(*limit, script_limit);
            assert!(*remaining < script_budget);
        } else {
            assert_eq!(*limit, Limit::FuelPerTick);
            assert!(*remaining < budget);
        }
    }
}

#[test]
fn table_append_migration_barriers_black_partial_and_mode_flipped_weak_tables() {
    // 1. Black weak-key table migrates unmarked hash entries into array via Table::append.
    // 2. Partial::Table mid-array cursor migrates unmarked hash entries past old_array_len.
    // 3. Mode flip "k" -> "v" -> "k" before reconcile_weak_modes still barriers migrated entries.
    let mut lua = fresh_gc_lua();
    lua.set_gc_stress(GcStress::Off);
    lua.exec(
        "setup",
        b"
        mt_flip = { __mode = 'k' }
        w_black = setmetatable({}, { __mode = 'k' })
        w_black[2] = { tag = 'black_2' }
        w_black[3] = { tag = 'black_3' }

        w_partial = setmetatable({}, { __mode = 'k' })
        for i = 1, 200 do w_partial[i] = i end
        w_partial[202] = { tag = 'partial_202' }

        w_flip = setmetatable({}, mt_flip)
        w_flip[2] = { tag = 'flip_2' }
        ",
    )
    .expect("setup");

    let w_black = match lua.global("w_black").unwrap() {
        Value::Table(t) => t.to_local(),
        other => panic!("expected table, got {other:?}"),
    };
    let w_partial = match lua.global("w_partial").unwrap() {
        Value::Table(t) => t.to_local(),
        other => panic!("expected table, got {other:?}"),
    };
    let w_flip = match lua.global("w_flip").unwrap() {
        Value::Table(t) => t.to_local(),
        other => panic!("expected table, got {other:?}"),
    };
    let mt_flip = match lua.global("mt_flip").unwrap() {
        Value::Table(t) => t.to_local(),
        other => panic!("expected table, got {other:?}"),
    };

    {
        let vm = lua.vm();
        vm.heap.fuel.left = 100_000;
        vm.gc_start().expect("gc_start");
        // Trace w_black and w_flip directly to Black while their hash entries remain White.
        vm.trace(SlotVal::table(w_black));
        vm.trace(SlotVal::table(w_flip));
        // Trace w_partial into a Partial::Table mid-array cursor (array: Some(100)).
        vm.trace(SlotVal::table(w_partial));
        assert!(matches!(
            &vm.heap.partial,
            Some(Partial::Table {
                id,
                array: Some(200),
                ..
            }) if *id == w_partial
        ));
        let done = vm.trace_gray(100).expect("partial array trace");
        assert!(!done);
        assert!(matches!(
            &vm.heap.partial,
            Some(Partial::Table {
                id,
                array: Some(from),
                ..
            }) if *id == w_partial && *from < 200
        ));

        // Migrate w_black[2..=3] into array while w_black is Black.
        vm.heap
            .raw_set_budgeted(w_black, SlotVal::number(1.0), SlotVal::TRUE)
            .expect("migrate w_black");
        // Migrate w_partial[202] into array while w_partial is Partial::Table mid-array.
        vm.heap
            .raw_set_budgeted(w_partial, SlotVal::number(201.0), SlotVal::TRUE)
            .expect("migrate w_partial");
        // Mode-flip "k" -> "v" -> "k" around w_flip migration before reconcile_weak_modes.
        let mode_key = SlotVal::string(vm.names.mode);
        let v_str = SlotVal::string(vm.heap.intern(b"v").expect("v"));
        let k_str = SlotVal::string(vm.heap.intern(b"k").expect("k"));
        vm.heap
            .raw_set_budgeted(mt_flip, mode_key, v_str)
            .expect("flip to v");
        vm.heap
            .raw_set_budgeted(w_flip, SlotVal::number(1.0), SlotVal::TRUE)
            .expect("migrate w_flip");
        vm.heap
            .raw_set_budgeted(mt_flip, mode_key, k_str)
            .expect("flip back to k");

        vm.gc_complete().expect("gc_complete");
    }

    let check = lua
        .exec(
            "check",
            b"return w_black[2].tag, w_black[3].tag, w_partial[202].tag, w_flip[2].tag",
        )
        .expect("check migrated values");
    assert_eq!(check.len(), 4);
    assert_eq!(lua.bytes(check[0]), Some(b"black_2".as_slice()));
    assert_eq!(lua.bytes(check[1]), Some(b"black_3".as_slice()));
    assert_eq!(lua.bytes(check[2]), Some(b"partial_202".as_slice()));
    assert_eq!(lua.bytes(check[3]), Some(b"flip_2".as_slice()));
}

#[test]
fn trace_proto_is_incremental_across_small_fuel_budgets() {
    let mut src = String::from("return function()\n  local t = {");
    for i in 0..4_000 {
        src.push_str(&format!("'k_{i}',"));
    }
    src.push_str("}\n  local fns = {");
    for i in 0..40 {
        src.push_str(&format!("function() return 'child_{i}' end,"));
    }
    src.push_str("}\n  return t[1], t[4000], fns[1](), fns[40]()\nend");

    let mut lua = fresh_gc_lua();
    let maker = lua.load("big_proto", src.as_bytes()).expect("load");
    let big_fn = lua.call(maker, &[]).expect("make fn")[0];
    lua.set_global("big_fn", big_fn).expect("set global");
    let big_fn_local = match big_fn {
        Value::Function(f) => f.to_local(),
        other => panic!("expected function, got {other:?}"),
    };

    {
        let vm = lua.vm();
        vm.heap.fuel.left = 100_000;
        vm.gc_start().expect("gc_start");
        // Directly trace `big_fn` to stage `Partial::Proto`, then drive `trace_gray` with only 10 fuel.
        assert!(vm.heap.partial.is_none());
        let _ = vm.trace(SlotVal::function(big_fn_local));
        assert!(
            matches!(&vm.heap.partial, Some(Partial::Proto { .. })),
            "trace(Function) must stage Partial::Proto for large proto"
        );

        vm.heap.fuel.left = 10;
        let res = vm.trace_gray(usize::MAX);
        assert!(
            matches!(res, Err(crate::LuaError::Limit(Limit::FuelPerCall))),
            "expected FuelPerCall, got {res:?}"
        );
        assert!(
            matches!(
                &vm.heap.partial,
                Some(Partial::Proto { const_idx, .. }) if *const_idx > 0 && *const_idx < 200
            ),
            "trace_proto must pause incrementally via Partial::Proto on 10-fuel budget instead of walking all 4,000 constants"
        );

        // Resume in small 20-fuel steps until Partial::Proto completes, then finish GC cleanly.
        let mut steps = 0usize;
        while matches!(&vm.heap.partial, Some(Partial::Proto { .. })) {
            vm.heap.fuel.left = 20;
            let _ = vm.trace_gray(usize::MAX);
            steps += 1;
            assert!(steps < 500, "incremental Partial::Proto must make progress");
        }
        assert!(
            steps >= 10,
            "expected multiple incremental steps for 4,000 constants, got {steps}"
        );
        vm.heap.fuel.left = 200_000;
        vm.gc_complete().expect("gc_complete");
    }

    let check = lua.exec("verify", b"return big_fn()").expect("verify");
    assert_eq!(check.len(), 4);
    assert_eq!(lua.bytes(check[0]), Some(b"k_0".as_slice()));
    assert_eq!(lua.bytes(check[1]), Some(b"k_3999".as_slice()));
    assert_eq!(lua.bytes(check[2]), Some(b"child_0".as_slice()));
    assert_eq!(lua.bytes(check[3]), Some(b"child_39".as_slice()));
}

#[test]
fn commit_finalizers_interrupted_mid_batch_preserves_older_finalizer() {
    let mut lua = fresh_gc_lua();
    lua.exec(
        "setup",
        b"
        fin_log = {}
        weak_poke = setmetatable({}, { __mode = 'v' })
        local u_old = newproxy(true)
        getmetatable(u_old).__gc = function()
            fin_log[#fin_log + 1] = 'u_old'
        end
        local filler_mt = { __gc = function() end }
        local base_filler = newproxy(true)
        getmetatable(base_filler).__gc = filler_mt.__gc
        for i = 1, 200 do
            local _ = newproxy(base_filler)
        end
        base_filler = nil
        local u_new = newproxy(true)
        local mt_new = getmetatable(u_new)
        mt_new.keep_old = u_old
        mt_new.__gc = function()
            fin_log[#fin_log + 1] = 'u_new'
        end
        u_old = nil
        u_new = nil
        ",
    )
    .expect("setup");

    let weak_poke = match lua.global("weak_poke").unwrap() {
        Value::Table(t) => t,
        other => panic!("expected table, got {other:?}"),
    };

    let paused = {
        let vm = lua.vm();
        vm.heap.fuel.left = 100_000;
        vm.gc_start().expect("gc_start");
        let mut hit = false;
        for _ in 0..50_000 {
            if vm.heap.phase != Phase::Marking {
                break;
            }
            vm.heap.fuel.left = 26;
            match vm.gc_advance(usize::MAX) {
                Ok(()) => {}
                Err(crate::LuaError::Limit(Limit::FuelPerCall)) => {
                    if matches!(
                        vm.gc_atomic_stage,
                        super::AtomicStage::CommitFinalizers { next, .. } if next > 0
                    ) {
                        hit = true;
                        break;
                    }
                }
                Err(other) => panic!("unexpected error: {other:?}"),
            }
        }
        hit
    };
    assert!(paused, "must pause mid-CommitFinalizers with next > 0");

    // Mutate a weak table during the pause so `gc_end_marking` sees `weak_dirty` and restarts Mark.
    lua.raw_set_unmetered(weak_poke, Value::Number(1.0), Value::Number(42.0))
        .expect("poke weak table");

    {
        let vm = lua.vm();
        vm.heap.fuel.left = 500_000;
        vm.gc_complete().expect("gc_complete");
    }
    lua.run_finalizers().expect("run_finalizers");

    let out = lua
        .exec("check", b"return table.concat(fin_log, ',')")
        .expect("check");
    assert_eq!(
        lua.bytes(out[0]),
        Some(b"u_new,u_old".as_slice()),
        "older finalizer must not be dropped when CommitFinalizers is interrupted mid-batch"
    );
}

#[test]
fn clear_weak_interrupted_mid_batch_does_not_expose_torn_snapshot() {
    let mut lua = fresh_gc_lua();
    lua.exec(
        "setup",
        b"
        w1 = setmetatable({}, { __mode = 'v' })
        w2 = setmetatable({}, { __mode = 'v' })
        do
            local x = { tag = 'shared_target' }
            w1[1] = x
            for i = 2, 120 do
                w1[i] = { i }
            end
            w2[1] = x
        end
        ",
    )
    .expect("setup");

    let w1 = match lua.global("w1").unwrap() {
        Value::Table(t) => t,
        other => panic!("expected table, got {other:?}"),
    };
    let w2 = match lua.global("w2").unwrap() {
        Value::Table(t) => t,
        other => panic!("expected table, got {other:?}"),
    };

    let paused = {
        let vm = lua.vm();
        vm.heap.fuel.left = 100_000;
        vm.gc_start().expect("gc_start");
        let mut hit = false;
        for _ in 0..50_000 {
            if vm.heap.phase != Phase::Marking {
                break;
            }
            vm.heap.fuel.left = 10;
            match vm.gc_advance(usize::MAX) {
                Ok(()) => {}
                Err(crate::LuaError::Limit(Limit::FuelPerCall)) => {
                    if vm.gc_atomic_stage == super::AtomicStage::ClearWeak
                        && vm
                            .gc_weak_clear
                            .is_some_and(|c| c.list > 1 || c.table_index > 0 || c.slot_index > 1)
                    {
                        hit = true;
                        break;
                    }
                }
                Err(other) => panic!("unexpected error: {other:?}"),
            }
        }
        hit
    };
    assert!(paused, "must pause mid-ClearWeak after scanning w1[1]");

    // Mid-GC snapshot must never be torn: w1[1] and w2[1] must agree.
    let mid_w1 = lua
        .raw_get_unmetered(w1, Value::Number(1.0))
        .expect("w1[1]");
    let mid_w2 = lua
        .raw_get_unmetered(w2, Value::Number(1.0))
        .expect("w2[1]");
    assert_eq!(
        mid_w1, mid_w2,
        "mid-ClearWeak snapshot must not be torn between w1[1] and w2[1]"
    );
    assert!(matches!(mid_w1, Value::Table(_)));

    // Rescuing x mid-ClearWeak must keep x consistently in BOTH w1[1] and w2[1] after GC finishes.
    lua.set_global("rescued", mid_w2).expect("root rescued");
    {
        let vm = lua.vm();
        vm.heap.fuel.left = 500_000;
        vm.gc_complete().expect("gc_complete");
    }
    let after = lua
        .exec(
            "check",
            b"return rescued.tag, w1[1] == rescued, w2[1] == rescued",
        )
        .expect("check");
    assert_eq!(lua.bytes(after[0]), Some(b"shared_target".as_slice()));
    assert_eq!(
        after[1],
        Value::Boolean(true),
        "w1[1] must keep rescued target"
    );
    assert_eq!(
        after[2],
        Value::Boolean(true),
        "w2[1] must keep rescued target"
    );
}

#[test]
fn lua_close_preserves_reverse_creation_order_during_incremental_gc() {
    for mode in ["idle", "marking", "sweeping"] {
        let mut lua = fresh_gc_lua();
        lua.exec(
            "setup",
            b"
            close_order = {}
            do
                local u1 = newproxy(true)
                getmetatable(u1).__gc = function()
                    close_order[#close_order + 1] = 'u1_older'
                end
            end
            u2_keep = newproxy(true)
            getmetatable(u2_keep).__gc = function()
                close_order[#close_order + 1] = 'u2_newer'
            end
            ",
        )
        .expect("setup");

        match mode {
            "idle" => {}
            "marking" => {
                let vm = lua.vm();
                vm.heap.fuel.left = 100_000;
                vm.gc_start().expect("gc_start");
                vm.gc_advance(32).expect("partial marking");
                assert_eq!(vm.heap.phase, Phase::Marking);
            }
            "sweeping" => {
                let vm = lua.vm();
                vm.heap.fuel.left = 100_000;
                vm.gc_start().expect("gc_start");
                while vm.heap.phase == Phase::Marking {
                    vm.gc_advance(64).expect("finish marking");
                }
                assert_eq!(vm.heap.phase, Phase::Sweeping);
            }
            _ => unreachable!(),
        }

        lua.close().expect("close");
        let out = lua
            .exec("check", b"return table.concat(close_order, ',')")
            .expect("check");
        assert_eq!(
            lua.bytes(out[0]),
            Some(b"u2_newer,u1_older".as_slice()),
            "Lua::close() must run in strict reverse creation order from phase={mode}"
        );
    }
}

#[test]
fn intern_does_not_revive_condemned_str_id_during_sweep_and_next_threshold_saturates() {
    // 1. Heap::intern must never revive an unpinned condemned StrId with the same generation.
    let mut lua = fresh_gc_lua();
    let dead_str = lua
        .string(b"condemned_sweep_revival_probe_unique")
        .expect("intern");
    assert_eq!(
        lua.bytes(dead_str),
        Some(b"condemned_sweep_revival_probe_unique".as_slice())
    );
    {
        let vm = lua.vm();
        vm.heap.fuel.left = 200_000;
        vm.gc_start().expect("gc_start");
        while vm.heap.phase == Phase::Marking {
            vm.gc_advance(256).expect("mark");
        }
        assert_eq!(vm.heap.phase, Phase::Sweeping);
        // Strings sweep has not reached `dead_str` yet; it is condemned so `bytes()` must be None.
        assert_eq!(vm.bytes(dead_str), None);
        // Re-interning the same bytes during SweepArena::Strings must allocate a new generation/slot,
        // NOT revive `dead_str`.
        let fresh_str = vm
            .new_string(b"condemned_sweep_revival_probe_unique")
            .expect("re-intern");
        assert_ne!(
            fresh_str, dead_str,
            "condemned StrId must not be reused with same generation"
        );
        assert_eq!(
            vm.bytes(dead_str),
            None,
            "condemned StrId must stay dead after re-interning identical bytes"
        );
        assert_eq!(
            vm.bytes(fresh_str),
            Some(b"condemned_sweep_revival_probe_unique".as_slice())
        );
        vm.pin(fresh_str).expect("pin fresh");
        vm.gc_complete().expect("gc_complete");
        assert_eq!(vm.bytes(dead_str), None);
        assert_eq!(
            vm.bytes(fresh_str),
            Some(b"condemned_sweep_revival_probe_unique".as_slice())
        );
    }

    // 2. Vm::next_threshold must use saturating arithmetic when Limits::memory == usize::MAX.
    let mut max_lua = Lua::new(
        Limits::DEFAULT.with_memory(usize::MAX),
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("usize::MAX limits");
    let vm = max_lua.vm();
    assert_eq!(vm.next_threshold(usize::MAX), usize::MAX / 8);
    assert_eq!(vm.next_threshold(usize::MAX - 10), (usize::MAX - 10) / 8);
    assert_eq!(
        vm.next_threshold((usize::MAX / 2) + 100),
        (usize::MAX / 2) + 100
    );
}

#[test]
fn paused_proto_parent_stack_is_counted_until_tracing_finishes() {
    let mut lua = fresh_gc_lua();
    let Value::Function(f) = lua
        .load(
            "proto_parents",
            b"return function() return 'one' end, function() return 'two' end",
        )
        .unwrap()
    else {
        panic!("expected a chunk")
    };
    let vm = lua.vm();
    vm.heap.fuel.left = 100_000;
    vm.gc_start().unwrap();
    vm.trace(SlotVal::function(f.to_local()));
    vm.heap.count_gray();
    let before = vm.heap.memory;
    vm.trace_gray(1).unwrap();
    let Some(Partial::Proto { parents, .. }) = &vm.heap.partial else {
        panic!("expected paused DFS")
    };
    assert_eq!(parents.len(), 1);
    assert_eq!(vm.heap.memory - before, parents.capacity() * 16);
    while matches!(vm.heap.partial, Some(Partial::Proto { .. })) {
        vm.trace_gray(1).unwrap();
    }
    assert_eq!(vm.heap.memory, before);
}

#[test]
fn readonly_upvalue_cache_preserves_semantics_gc_and_host_mutation() {
    let script = br#"
        -- Read-only captures exercise the one-, two-, and many-upvalue layouts.
        local function make_immutable()
            local t = {10, 20}
            local s = "tag"
            local c = 5
            local f1 = function() return t[1] end
            local f2 = function() return t[2] + c end
            local f3 = function() return s .. ":" .. (t[1] + t[2] + c) end
            return f1, f2, f3
        end
        local f1, f2, f3 = make_immutable()
        assert(f1() == 10 and f2() == 25 and f3() == "tag:35")

        -- Non-recursive local function, recursive local function, and mutual recursion.
        local function helper(v) return v * 2 end
        local function fact(n) if n <= 1 then return 1 end return n * fact(n - 1) end
        local even
        local function odd(n) return n > 0 and even(n - 1) end
        function even(n) return n == 0 or odd(n - 1) end
        local function wrap(x) return helper(x) + fact(x) end
        assert(wrap(4) == 8 + 24)
        assert(even(6) and not odd(6) and odd(5))

        -- Numeric and generic for-loop captures produce independent per-iteration values.
        local num_fns = {}
        for i = 1, 5 do
            local x = {i * 10}
            num_fns[i] = function() return i + x[1] end
        end
        for i = 1, 5 do
            assert(num_fns[i]() == i * 11)
        end

        local gen_fns = {}
        local src = {a = 1, b = 2, c = 3}
        for k, v in pairs(src) do
            gen_fns[k] = function() return k .. "=" .. v end
        end
        assert(gen_fns.a() == "a=1" and gen_fns.b() == "b=2" and gen_fns.c() == "c=3")

        -- Backward goto over a captured immutable local produces distinct bindings per pass.
        local goto_fns = {}
        local n = 0
        ::again::
        n = n + 1
        local snap = n * 100
        goto_fns[n] = function() return snap end
        if n < 3 then goto again end
        assert(goto_fns[1]() == 100 and goto_fns[2]() == 200 and goto_fns[3]() == 300)

        -- Mixed mutable + immutable multi-level nested capture.
        local base = 100
        local acc = 0
        local function outer()
            local factor = 3
            return function(delta)
                acc = acc + delta
                return base + acc * factor
            end
        end
        local step = outer()
        assert(step(2) == 106 and step(5) == 121)
    "#;
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let mut lua = Lua::new(
            Limits::DEFAULT
                .with_fuel_per_call(1 << 24)
                .with_fuel_per_tick(1 << 24),
            Keys {
                hash: [11, 22],
                random: 33,
            },
        )
        .expect("lua");
        lua.set_gc_stress(stress);
        lua.exec("value_uv", script).expect("script succeeds");
    }

    // Read-only bindings keep shared cells for host reflection.
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let before_cells = lua.vm().heap.cells.live();
    let f = lua
        .exec(
            "no_cells",
            b"local a, b = 10, 20; return function() return a + b end",
        )
        .expect("exec")[0];
    assert_eq!(
        lua.vm().heap.cells.live(),
        before_cells + 2,
        "one shared cell per captured binding"
    );
    assert_eq!(
        lua.vm().get_upvalue(f, 0),
        Some(("a".to_owned(), Value::Number(10.0)))
    );
    assert_eq!(
        lua.vm()
            .set_upvalue(f, 0, Value::Number(40.0))
            .expect("set"),
        Some("a".to_owned())
    );
    assert_eq!(lua.call(f, &[]).expect("call"), vec![Value::Number(60.0)]);

    // A host write to a read-only binding refreshes the active frame cache.
    let mutate = std::sync::Arc::new(|vm: &mut crate::Vm, args: crate::Args| {
        let target = vm.arg(args, 0);
        let new_val = vm.arg(args, 1);
        vm.set_upvalue(target, 0, new_val)?;
        Ok(0)
    });
    let host_fn = lua.function("mutate_uv", mutate).expect("host fn");
    lua.set_global("mutate_uv", host_fn).expect("set global");
    let out = lua
        .exec(
            "active_uv_mutate",
            b"local x = 1; local f; f = function() local a = x; mutate_uv(f, 99); return a, x end; return f()",
        )
        .expect("active mutate");
    assert_eq!(out, vec![Value::Number(1.0), Value::Number(99.0)]);
}

#[test]
fn environment_changes_during_metamethods_and_nested_host_calls_are_visible() {
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let via_host = lua
        .function(
            "reenter",
            std::sync::Arc::new(|vm, args| {
                vm.call(vm.arg(args, 0), &[])?;
                Ok(0)
            }),
        )
        .expect("host");
    lua.set_global("reenter", via_host).expect("global");
    lua.exec(
        "environment_changes",
        br#"
        local setfenv, assert, reenter = setfenv, assert, reenter
        local old, new = { marker = 1 }, { marker = 2 }
        local function via_meta()
            local t = setmetatable({}, {__index = function()
                setfenv(via_meta, new)
            end})
            local before = marker
            local _ = t.absent
            return before, marker
        end
        old.setmetatable = setmetatable
        setfenv(via_meta, old)
        local a, b = via_meta()
        assert(a == 1 and b == 2, "metamethod should update caller environment")

        local function via_host()
            local before = marker
            reenter(function() setfenv(via_host, new) end)
            return before, marker
        end
        setfenv(via_host, old)
        a, b = via_host()
        assert(a == 1 and b == 2, "nested host call should update caller environment")
    "#,
    )
    .expect("environment changes must be visible");
}

#[test]
fn reflected_upvalue_write_updates_the_live_local_and_sibling_closures() {
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let mutate = lua
        .function(
            "mutate",
            std::sync::Arc::new(|vm, args| {
                let name = vm.set_upvalue(vm.arg(args, 0), 0, Value::Number(2.0))?;
                assert_eq!(name.as_deref(), Some("x"));
                Ok(0)
            }),
        )
        .expect("host");
    lua.set_global("mutate", mutate).expect("global");
    let out = lua
        .exec(
            "reflected_upvalue",
            br#"
        local x = 1
        local function first() return x end
        local function second() return x end
        mutate(first)
        return x, first(), second()
    "#,
        )
        .expect("script");
    assert_eq!(out, vec![Value::Number(2.0); 3]);
}

#[test]
fn cached_index_table_lookup_pays_for_the_metamethod_hop() {
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let values = lua
        .exec(
            "index_fuel",
            br#"
        local fields = { answer = 42 }
        return function(t) return t.answer end, fields, setmetatable({}, {__index = fields})
    "#,
        )
        .expect("setup");
    for _ in 0..2 {
        let mut prices = [0; 2];
        for (object, price) in values[1..].iter().zip(&mut prices) {
            lua.begin_tick();
            let fuel = lua.tick_fuel_left();
            assert_eq!(
                lua.call(values[0], &[*object]).expect("read"),
                vec![Value::Number(42.0)]
            );
            *price = fuel - lua.tick_fuel_left();
        }
        assert_eq!(prices[1], prices[0] + 1, "one table-valued __index hop");
    }
}

#[test]
fn string_identity_paths_enforce_the_current_string_limit() {
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let values = lua
        .exec(
            "string_limit",
            br#"
        local s = string.rep("A", 256)
        return function() return string.sub(s, 1) end,
               function() return string.upper(s) end,
               function() return string.gsub(s, "z", "x") end,
               function() return string.gsub(s, "A", "x", 0) end
    "#,
        )
        .expect("setup");
    lua.set_limits(Limits::DEFAULT.with_string_length(128))
        .expect("lower string limit");
    for function in values {
        lua.begin_tick();
        let error = lua.call(function, &[]).expect_err("oversized result");
        assert!(error.to_string().contains("string length"), "{error}");
    }
}

#[test]
fn string_buffer_reserves_capacity_before_growing() {
    let lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let mut vm = lua.into_vm();
    vm.with_buf(|vm, out| {
        let before = vm.heap.transient;
        out.push(vm, b'a')?;
        assert_eq!(vm.heap.transient - before, out.bytes.capacity());
        out.extend(vm, &[b'a'; 129])?;
        assert_eq!(vm.heap.transient - before, out.bytes.capacity());
        Ok(())
    })
    .expect("buffer");
    assert_eq!(vm.heap.transient, 0);
}

#[test]
fn shrinking_swept_userdata_reduces_the_next_live_allocation_budget() {
    let mut lua = fresh_gc_lua();
    let size = 2 << 20;
    let ud = lua.vm().userdata(0u8, None, size).expect("userdata");
    lua.pin(ud).expect("root userdata");
    lua.collect().expect("baseline collect");
    let vm = lua.vm();
    let before = vm.gc_threshold;
    assert!(before >= size);

    enter_sweeping(&mut lua);
    sweep_until_arena(&mut lua, super::SweepArena::Threads);
    let vm = lua.vm();
    let Value::Userdata(ud) = ud else {
        unreachable!("userdata")
    };
    let id = ud.to_local();
    let retained = vm.heap.userdata.get(id).bytes;
    vm.resize_userdata_bytes(id, retained - 8192)
        .expect("shrink userdata");
    vm.gc_complete().expect("finish sweeping");
    assert_eq!(vm.gc_threshold, before - 8192);
}

#[test]
fn tail_calls_respect_a_call_depth_limit_lowered_by_a_host_callback() {
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let lower = lua
        .function(
            "lower",
            std::sync::Arc::new(|vm, _| {
                vm.set_limits(vm.limits().with_call_depth(0))?;
                Ok(0)
            }),
        )
        .expect("host");
    lua.set_global("lower", lower).expect("global");
    let error = lua
        .exec(
            "tail",
            br#"
        local function f(n)
            if n > 0 then return 42 end
            lower()
            return f(1)
        end
        return f(0)
    "#,
        )
        .expect_err("tail call after lowering depth to zero");
    assert!(error.to_string().contains("stack overflow"), "{error}");
}

#[test]
fn pic_four_way_polymorphic_two_hop_index_and_tombstone_tmcache_are_deterministic() {
    let script = br#"
        -- 4-way polymorphic own-table read/write + 5th-shape fallback
        local objs = {
            { x = 10, a = 1 },
            { b = 2, x = 20 },
            { c = 3, d = 4, x = 30 },
            { e = 5, f = 6, g = 7, x = 40 },
            { h = 8, i = 9, j = 10, k = 11, x = 50 },
        }
        local function sum_x(list)
            local s = 0
            for round = 1, 8 do
                for idx = 1, #list do
                    local o = list[idx]
                    s = s + o.x
                    o.x = o.x + 1
                end
            end
            return s
        end
        local s1 = sum_x(objs)

        -- 2-hop __index inheritance + derived override
        local Base = {}
        Base.__index = Base
        function Base:ping(k) return self.id * 10 + k end
        function Base:only_base() return self.id + 100 end

        local SubA = setmetatable({}, Base)
        SubA.__index = SubA
        function SubA:ping(k) return self.id * 100 + k end

        local SubB = setmetatable({}, Base)
        SubB.__index = SubB

        local insts = {
            setmetatable({ id = 1 }, SubA),
            setmetatable({ id = 2 }, SubB),
            setmetatable({ a = 0, id = 3 }, SubA),
            setmetatable({ a = 0, b = 0, id = 4 }, SubB),
        }
        local s2 = 0
        for round = 1, 6 do
            for idx = 1, #insts do
                local it = insts[idx]
                s2 = s2 + it:ping(round) + it:only_base()
            end
        end

        -- Tombstone resurrection on a metatable must invalidate negative tmcache
        local mt = { __eq = function(u, v) return u.v == v.v end }
        local u = setmetatable({ v = 7 }, mt)
        local v = setmetatable({ v = 7 }, mt)
        assert(u == v)
        mt.__eq = nil
        assert(u ~= v)
        mt.__eq = function(a, b) return a.v == b.v end
        assert(u == v)

        return s1, s2
    "#;
    let mut reference: Option<(Vec<Value>, u64)> = None;
    for (hash, stress) in [
        ([17, 31], GcStress::Off),
        ([104_729, 999_983], GcStress::Off),
        ([17, 31], GcStress::Incremental),
    ] {
        let mut lua = Lua::new(Limits::DEFAULT, Keys { hash, random: 7 }).expect("lua");
        lua.set_gc_stress(stress);
        let out = lua.exec("pic", script).expect("runs");
        let fuel = Limits::DEFAULT.fuel_per_tick - lua.tick_fuel_left();
        if let Some((ref_out, ref_fuel)) = &reference {
            assert_eq!(&out, ref_out);
            if stress == GcStress::Off {
                assert_eq!(fuel, *ref_fuel);
            }
        } else {
            reference = Some((out, fuel));
        }
    }
}

#[test]
fn dup_table_matches_record_semantics_rekey_and_gc() {
    let script = br#"
        local function make(a, b, c)
            return { x = a, y = b, z = c }
        end
        local t = make(10, nil, 30)
        local keys = {}
        for k, v in pairs(t) do
            keys[#keys + 1] = k .. "=" .. tostring(v)
        end
        local ok = pcall(next, t, "y")
        assert(not ok, "nil field must not create a live/tombstone entry")

        -- Fallback cases: duplicate keys and __mode
        local dup = { a = 1, a = 2 }
        assert(dup.a == 2)
        local weak = setmetatable({}, { __mode = "v" })
        weak.k = {}
        collectgarbage("collect")
        assert(weak.k == nil)

        return table.concat(keys, ","), t.x + t.z
    "#;
    for (hash, stress) in [
        ([1, 2], GcStress::Off),
        ([987_654, 321_098], GcStress::Incremental),
        ([1, 2], GcStress::Full),
    ] {
        let mut lua = Lua::new(Limits::DEFAULT, Keys { hash, random: 9 }).expect("lua");
        lua.set_gc_stress(stress);
        let res = lua.exec("dup_table", script).expect("runs");
        assert_eq!(res.len(), 2);
        assert_eq!(res[1], Value::Number(40.0));
        assert_eq!(lua.bytes(res[0]).expect("bytes"), b"x=10,z=30");
    }

    // Rekey must keep record tables created by Op::DupTable lookup-consistent.
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [11, 22],
            random: 33,
        },
    )
    .expect("lua");
    lua.exec(
        "rekey_setup",
        b"rec = { alpha = 1, beta = 2, gamma = 3, delta = 4 }",
    )
    .expect("setup");
    lua.vm().heap.rekey([999_991, 888_887]);
    let sum = lua
        .exec(
            "rekey_check",
            b"return rec.alpha + rec.beta + rec.gamma + rec.delta",
        )
        .expect("check");
    assert_eq!(sum, vec![Value::Number(10.0)]);
}

#[test]
fn pattern_cache_does_not_alias_after_65536_string_slot_reuses() {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(u64::MAX)
            .with_fuel_per_tick(u64::MAX),
        Keys {
            hash: [193, 271],
            random: 11,
        },
    )
    .expect("lua");
    let script = br#"
        local find, gsub, fmt, gc = string.find, string.gsub, string.format, collectgarbage
        local n = 0
        local function dyn() n = n + 1 return "a" .. n .. "x*" end
        gc() gc()
        local id1
        do
            local p = dyn()
            assert(find("a1", p) == 1)
            id1 = fmt("%p", p)
        end
        gc()
        local wrapped_n
        for round = 1, 70000 do
            do
                local p = dyn()
                if round > 65000 and fmt("%p", p) == id1 then
                    local subject = "a" .. n
                    assert(find(subject, p) == 1, "pattern cache aliased stale pattern on find")
                    assert(gsub(subject, p, "Z") == "Z", "pattern cache aliased stale pattern on gsub")
                    wrapped_n = n
                    break
                end
            end
            gc()
        end
        assert(wrapped_n ~= nil, "expected string slot to wrap 16-bit generation within 70000 cycles")
        gc()
        return wrapped_n
    "#;
    let out = lua.exec("pattern_cache_wrap", script).expect("runs");
    assert!(matches!(out.as_slice(), [Value::Number(n)] if *n > 65_000.0));
    // Collecting after dropping the wrapped pattern sweeps dead pattern_cache entries too.
    lua.collect().expect("collect");
    let vm = lua.vm();
    assert!(
        vm.pattern_cache.iter().all(|slot| slot.is_none()),
        "dead pattern_cache entries must not survive collection"
    );
}

#[test]
fn foreach_builtin_cache_does_not_hijack_closure_after_65536_function_slot_reuses() {
    // 1. Collect builtin `next`, wrap its function slot past 65,536, and verify a user iterator closure
    //    reusing the exact same (index, gen16) is not hijacked by the `OP_FOREACH_CALL` fast path.
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(u64::MAX)
            .with_fuel_per_tick(u64::MAX),
        Keys {
            hash: [193, 271],
            random: 13,
        },
    )
    .expect("lua");
    let script_next = br#"
        local gc, fmt, ts = collectgarbage, string.format, tostring
        local t = { 10, 20, 30 }
        local next_id = fmt("%p", next)
        next = nil
        pairs = nil
        gc() gc()
        local x = 0
        local wrapped = false
        for round = 1, 70000 do
            do
                local iter = function(s, c)
                    x = x + 1
                    if c == nil then return "mine", "mine" end
                end
                if round > 65000 and fmt("%p", iter) == next_id then
                    local out = {}
                    for k, v in iter, t do
                        out[#out + 1] = ts(k) .. "=" .. ts(v)
                        assert(#out <= 2, "user iterator hijacked by builtin next fast path")
                    end
                    assert(table.concat(out, ",") == "mine=mine")
                    wrapped = true
                    break
                end
            end
            gc()
        end
        assert(wrapped, "expected closure slot to wrap onto dead next_fn handle")
        return true
    "#;
    assert_eq!(
        lua.exec("next_fn_wrap", script_next).expect("next_fn_wrap"),
        vec![Value::Boolean(true)]
    );
    assert!(
        lua.vm().next_fn.is_none(),
        "dead next_fn cache must be cleared"
    );

    // 2. Same check for builtin `ipairs_aux`.
    let mut lua_ipairs = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(u64::MAX)
            .with_fuel_per_tick(u64::MAX),
        Keys {
            hash: [193, 271],
            random: 17,
        },
    )
    .expect("lua");
    let script_ipairs = br#"
        local gc, fmt, ts = collectgarbage, string.format, tostring
        local t = { 10, 20, 30 }
        local aux_id
        do
            local aux = ipairs(t)
            aux_id = fmt("%p", aux)
        end
        ipairs = nil
        gc() gc()
        local x = 0
        local wrapped = false
        for round = 1, 70000 do
            do
                local iter = function(s, c)
                    x = x + 1
                    if c == 0 then return "mine", "mine" end
                end
                if round > 65000 and fmt("%p", iter) == aux_id then
                    local out = {}
                    for k, v in iter, t, 0 do
                        out[#out + 1] = ts(k) .. "=" .. ts(v)
                        assert(#out <= 2, "user iterator hijacked by builtin ipairs fast path")
                    end
                    assert(table.concat(out, ",") == "mine=mine")
                    wrapped = true
                    break
                end
            end
            gc()
        end
        assert(wrapped, "expected closure slot to wrap onto dead ipairs_fn handle")
        return true
    "#;
    assert_eq!(
        lua_ipairs
            .exec("ipairs_fn_wrap", script_ipairs)
            .expect("ipairs_fn_wrap"),
        vec![Value::Boolean(true)]
    );
    assert!(
        lua_ipairs.vm().ipairs_fn.is_none(),
        "dead ipairs_fn cache must be cleared"
    );
}

#[test]
fn tombstone_key_and_inline_cache_do_not_corrupt_table_after_65536_string_slot_reuses() {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(u64::MAX)
            .with_fuel_per_tick(u64::MAX),
        Keys {
            hash: [193, 271],
            random: 19,
        },
    )
    .expect("lua");
    let script = br#"
        local gc, fmt = collectgarbage, string.format
        local T, A = {}, {}
        local wk = setmetatable({}, { __mode = "k" })
        local wv = setmetatable({}, { __mode = "v" })
        local wb = setmetatable({}, { __mode = "kv" })
        local n = 1
        gc() gc()
        local id1
        do
            local s1 = "qa_" .. n
            T[s1] = 1 T.a1 = 1 T.b1 = 1 T.c1 = 1 T.d1 = 1 T[s1] = nil
            wk[s1] = 1 wk[s1] = nil
            wv[s1] = 1 wv[s1] = nil
            wb[s1] = 1 wb[s1] = nil
            -- A table keeps a removed name until it is rebuilt: more keys than they have room for rebuild them all.
            for i = 1, 8 do
                local key = "more_" .. i
                T[key] = i wk[key] = i wv[key] = i wb[key] = i
            end
            id1 = fmt("%p", s1)
        end
        gc()
        local wrapped = false
        for round = 1, 70000 do
            do
                n = n + 1
                local s2 = "qa_" .. n
                if round > 65000 and fmt("%p", s2) == id1 then
                    local set, get = loadstring(
                        "return function(t, v) t." .. s2 .. " = v end, function(t) return t." .. s2 .. " end"
                    )()
                    -- Prime the store inline cache on A (entry slot 0), then store into T.
                    set(A, 1) set(A, 2) set(A, 3)
                    set(T, 5)
                    assert(get(T) == 5, "inline cache read missed stored value")
                    assert(T[s2] == 5, "table lookup missed stored value after wraparound")
                    assert(rawget(T, s2) == 5, "rawget missed stored value after wraparound")
                    rawset(T, s2, 6)
                    local seen = {}
                    for k, v in pairs(T) do
                        if k == s2 then seen[#seen + 1] = v end
                    end
                    assert(#seen == 1 and seen[1] == 6, "duplicate or corrupted key after rawset")
                    -- Verify weak-mode tables also let go of the old key.
                    for _, wt in ipairs({ wk, wv, wb }) do
                        set(wt, 9)
                        assert(rawget(wt, s2) == 9)
                        rawset(wt, s2, 10)
                        local wseen = 0
                        for k, v in pairs(wt) do
                            if k == s2 then
                                wseen = wseen + 1
                                assert(v == 10)
                            end
                        end
                        assert(wseen == 1)
                    end
                    wrapped = true
                    break
                end
            end
            gc()
        end
        assert(wrapped, "expected string slot to wrap 16-bit generation within 70000 cycles")
        return true
    "#;
    assert_eq!(
        lua.exec("tombstone_wrap", script).expect("tombstone_wrap"),
        vec![Value::Boolean(true)]
    );
}

/// No table is rebuilt here: a collection takes the removed key away with its object.
#[test]
fn removed_object_key_does_not_pass_for_an_object_after_65536_table_slot_reuses() {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(u64::MAX)
            .with_fuel_per_tick(u64::MAX),
        Keys {
            hash: [193, 271],
            random: 19,
        },
    )
    .expect("lua");
    let script = br#"
        local gc, fmt = collectgarbage, string.format
        local modes = { "none", "k", "v", "kv" }
        local tables, id = {}, nil
        for i, mode in ipairs(modes) do
            tables[i] = setmetatable({}, { __mode = mode ~= "none" and mode or nil })
        end
        do
            local first = {}
            for i = 1, #tables do
                tables[i][first] = 1
                tables[i].kept = 2
                tables[i][first] = nil
            end
            id = fmt("%p", first)
        end
        gc() gc()
        for round = 1, 70000 do
            do
                local object = {}
                if fmt("%p", object) == id then
                    for i, mode in ipairs(modes) do
                        local t = tables[i]
                        assert(not pcall(next, t, object), mode .. ": it was never a key")
                        t[object] = 3
                        local first, _ = next(t)
                        assert(first == "kept", mode .. ": it comes after the key that was there")
                        assert(next(t, first) == object, mode)
                    end
                    return round
                end
            end
            gc()
        end
    "#;
    let [Value::Number(round)] = lua.exec("object_wrap", script).expect("object_wrap")[..] else {
        panic!("expected a table slot to wrap its 16-bit generation within 70000 cycles");
    };
    assert!(round > 60_000.0, "the address came again in round {round}");
}

#[test]
fn xpcall_handler_counts_failing_resumable_builtin_c_frame() {
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [193, 271],
            random: 0,
        },
    )
    .expect("state");
    let script = br#"
        local G = getfenv(0)
        local function check_c_frame(name, f)
            local env = setmetatable({ mark = name }, { __index = G })
            setfenv(f, env)
            local got2, got3, set3_ok
            local ok = xpcall(f, function()
                got2 = getfenv(2)
                got3 = getfenv(3)
                set3_ok = pcall(setfenv, 3, { hijacked = true })
                return "handled"
            end)
            assert(not ok, name .. ": expected error")
            assert(got2 == G, name .. ": level 2 must be failing C builtin")
            assert(got3 == env, name .. ": level 3 must be Lua caller")
            assert(not set3_ok, name .. ": setfenv(3) inside pcall must reject C builtin frame")
            assert(getfenv(f) == env, name .. ": Lua caller env must remain intact")
        end

        -- Argument validation errors on all 8 resumable builtins + non-resumable controls.
        check_c_frame("pcall_arg", function() local x = pcall() end)
        check_c_frame("xpcall_arg0", function() local x = xpcall() end)
        check_c_frame("xpcall_arg1", function() local x = xpcall(function() end, 123) end)
        check_c_frame("tostring_arg", function() local x = tostring() end)
        check_c_frame("gsub_arg", function() local x = string.gsub() end)
        check_c_frame("sort_arg", function() local x = table.sort() end)
        check_c_frame("foreach_arg", function() local x = table.foreach() end)
        check_c_frame("foreachi_arg", function() local x = table.foreachi() end)
        check_c_frame("move_arg", function() local x = table.move() end)
        check_c_frame("rep_arg", function() local x = string.rep() end)
        check_c_frame("error_call", function() error("boom") end)

        -- Mid-run errors in resumable builtins (before continuation push and during continuation).
        check_c_frame("gsub_bad_pat_sync", function() local x = string.gsub("a", "%", "x") end)
        check_c_frame("gsub_bad_pat_fn", function() local x = string.gsub("a", "%", function() return "x" end) end)
        check_c_frame("gsub_bad_repl_fn", function() local x = string.gsub("a", "a", function() return {} end) end)
        check_c_frame("gsub_bad_repl_tbl", function() local x = string.gsub("a", "a", { a = {} }) end)
        check_c_frame("gsub_bad_repl_type", function() local x = string.gsub("a", "a", true) end)
        check_c_frame("sort_bad_order", function() local x = table.sort({ 3, 1, 2, 5, 4, 9, 7, 8, 6 }, function() return true end) end)
        check_c_frame("sort_cmp_num_str", function() local x = table.sort({ 1, "x" }) end)
        check_c_frame("sort_cmp_tables", function() local x = table.sort({ {}, {} }) end)
        check_c_frame("tostring_noncallable", function() local x = tostring(setmetatable({}, { __tostring = 5 })) end)
        check_c_frame("foreach_bad_fn", function() local x = table.foreach({ 1 }, 5) end)
        check_c_frame("foreachi_bad_fn", function() local x = table.foreachi({ 1 }, 5) end)
        check_c_frame("move_bad_dst", function() local x = table.move({ 1 }, 1, 1, 1, 5) end)
        check_c_frame("concat_bad_elem", function() local x = table.concat({ {} }) end)
        check_c_frame("format_bad_num", function() local x = string.format("%d", "x") end)
        check_c_frame("next_bad_key", function() local x = next({}, "x") end)

        -- VM error control: no C frame between handler and Lua caller.
        local vm_f = function() local x = nil + 1 end
        local vm_env = setmetatable({ mark = "vm_err" }, { __index = G })
        setfenv(vm_f, vm_env)
        local vm2
        xpcall(vm_f, function()
            vm2 = getfenv(2)
            return "handled"
        end)
        assert(vm2 == vm_env, "VM error must expose Lua caller at level 2")
        return true
    "#;
    assert_eq!(
        lua.exec("xpcall_resumable_c_frame", script)
            .expect("xpcall_resumable_c_frame"),
        vec![Value::Boolean(true)]
    );
}

#[test]
fn reentrant_pcall_with_handler_restores_vm_state_on_limit_error() {
    let limits = Limits::DEFAULT
        .with_fuel_per_call(2_000)
        .with_fuel_per_tick(10_000);
    let mut lua = Lua::new(
        limits,
        Keys {
            hash: [11, 22],
            random: 33,
        },
    )
    .expect("lua");

    let checked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let checked_cb = std::sync::Arc::clone(&checked);
    let probe = lua
        .function(
            "probe_pcall",
            std::sync::Arc::new(move |vm, args| {
                let inner = vm.arg(args, 0);
                let before_frames = vm.frames.len();
                let before_conts = vm.conts.len();
                let before_stack = vm.stack.len();
                let before_native = vm.native_depth;
                let before_site = vm.call_site;

                let res = vm.pcall_with_handler(inner, &[], Value::Nil);
                assert!(
                    matches!(res, Err(crate::LuaError::Limit(Limit::FuelPerCall))),
                    "expected FuelPerCall, got {res:?}"
                );
                assert_eq!(
                    vm.frames.len(),
                    before_frames,
                    "pcall_with_handler leaked Lua frames on Limit error"
                );
                assert_eq!(
                    vm.conts.len(),
                    before_conts,
                    "pcall_with_handler leaked continuations on Limit error"
                );
                assert_eq!(
                    vm.stack.len(),
                    before_stack,
                    "pcall_with_handler leaked stack slots on Limit error"
                );
                assert_eq!(
                    vm.native_depth, before_native,
                    "pcall_with_handler leaked native_depth on Limit error"
                );
                assert_eq!(
                    vm.call_site, before_site,
                    "pcall_with_handler clobbered call_site on Limit error"
                );
                checked_cb.store(true, std::sync::atomic::Ordering::SeqCst);
                Err(res.unwrap_err())
            }),
        )
        .expect("probe");
    lua.set_global("probe_pcall", probe).expect("set global");

    let err = lua
        .exec(
            "reentrant_pcall_limit",
            b"local function burn(n)\n\
                if n > 0 then\n\
                    return pcall(burn, n - 1)\n\
                end\n\
                while true do end\n\
              end\n\
              return probe_pcall(function() return burn(3) end)",
        )
        .expect_err("must hit FuelPerCall");
    assert_eq!(err, crate::Error::Limit(Limit::FuelPerCall));
    assert!(checked.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn lua_reentrant_pcall_with_handler_locates_error_and_restores_state() {
    let mut other = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("other");
    let foreign_handler = other.load("foreign", b"return 1").expect("foreign fn");

    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(2_000)
            .with_fuel_per_tick(10_000),
        Keys {
            hash: [4, 5],
            random: 6,
        },
    )
    .expect("lua");

    let checked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let checked_cb = std::sync::Arc::clone(&checked);
    let probe = lua
        .function(
            "probe_lua_pcall",
            std::sync::Arc::new(move |vm, args| {
                let inner = vm.arg(args, 0);
                vm.with_owned(|mut owned| {
                    let before_frames = owned.vm_ref().frames.len();
                    let before_conts = owned.vm_ref().conts.len();
                    let before_stack = owned.vm_ref().stack.len();

                    // 1. Invalid handler must be located with Lua traceback.
                    let (bad_res, _) = owned.pcall_with_handler(inner, &[], foreign_handler);
                    match bad_res {
                        Err(crate::Error::Runtime { traceback, .. }) => {
                            assert!(
                                !traceback.is_empty(),
                                "re-entrant Lua::pcall_with_handler runtime error must include traceback"
                            );
                        }
                        other => panic!("expected located Runtime error, got {other:?}"),
                    }

                    // 2. Hard limit must unwind nested frames/continuations/stack cleanly.
                    let (lim_res, _) = owned.pcall_with_handler(inner, &[], Value::Nil);
                    assert!(
                        matches!(lim_res, Err(crate::Error::Limit(Limit::FuelPerCall))),
                        "expected FuelPerCall, got {lim_res:?}"
                    );
                    assert_eq!(owned.vm_ref().frames.len(), before_frames);
                    assert_eq!(owned.vm_ref().conts.len(), before_conts);
                    assert_eq!(owned.vm_ref().stack.len(), before_stack);
                    checked_cb.store(true, std::sync::atomic::Ordering::SeqCst);
                    (Some(owned), Err(crate::LuaError::Limit(Limit::FuelPerCall)))
                })
            }),
        )
        .expect("probe_lua_pcall");
    lua.set_global("probe_lua_pcall", probe)
        .expect("set global");

    let err = lua
        .exec(
            "lua_reentrant_pcall",
            b"local function spin()\n\
                local function deeper() while true do end end\n\
                return pcall(deeper)\n\
              end\n\
              return probe_lua_pcall(spin)",
        )
        .expect_err("must hit FuelPerCall");
    assert_eq!(err, crate::Error::Limit(Limit::FuelPerCall));
    assert!(checked.load(std::sync::atomic::Ordering::SeqCst));
}
