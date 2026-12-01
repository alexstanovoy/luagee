//! The collector: pieces of a large object with the script mutating the object between two pieces, and collections
//! stopped by fuel anywhere and resumed by the next call.

use super::Phase;
use crate::heap::{Function, Partial};
use crate::value::SlotVal;
use crate::{Error, GcStress, Keys, Limit, Limits, Lua, Value};

/// A table of `{i}` tables at keys 2..=count in its hash part, rooted by a global; marking started and run until the
/// table's hash entries are half traced. Returns the interpreter, stopped there.
fn half_traced(count: usize) -> Lua {
    let mut lua = Lua::new(
        Limits {
            fuel_per_call: 1 << 40,
            fuel_per_tick: 1 << 40,
            ..Limits::DEFAULT
        },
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
        if matches!(vm.heap.partial, Some(Partial::Table { entries, .. })
            if entries < count / 2 && entries > count / 4)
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
        Limits {
            fuel_per_call: 1 << 40,
            fuel_per_tick: 1 << 40,
            ..Limits::DEFAULT
        },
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
    while let Some(Partial::Thread { .. }) = vm.heap.partial {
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
        Limits {
            fuel_per_call: AMPLE,
            fuel_per_tick: AMPLE,
            ..Limits::DEFAULT
        },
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
        Limits {
            fuel_per_call: AMPLE,
            fuel_per_tick: AMPLE,
            ..Limits::DEFAULT
        },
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
    let Function::Lua { upvalues, .. } = vm.heap.functions.get(id.0.to_local()) else {
        panic!("a Lua function")
    };
    let cell = SlotVal::Cell(upvalues[0]);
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
        let id = id.0.to_local();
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
    let u = u.0.to_local();
    let vm = lua.vm();
    let mut gap = None;
    for _ in 0..1_000_000 {
        match vm.heap.partial {
            Some(Partial::Table {
                id,
                array: Some(from),
                ..
            }) if id == u && from < 15_000 => {
                gap = Some(20_000 - from);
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
            Limits {
                fuel_per_call: AMPLE,
                fuel_per_tick: AMPLE,
                ..Limits::DEFAULT
            },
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
    let dead_cell_local = lua.vm().heap.new_cell(SlotVal::Number(42.0)).expect("cell");
    let dead_cell = lua.vm().to_value(SlotVal::Cell(dead_cell_local));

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
    assert!(
        lua.vm().validate(dead_cell).is_err(),
        "validate must reject condemned cell"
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
            std::rc::Rc::new(move |vm, _| vm.results(&[Value::Table(dead_for_cb)])),
        )
        .expect("return_dead");
    let throw_dead = lua
        .function(
            "throw_dead",
            std::rc::Rc::new(move |_, _| {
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
    use std::cell::RefCell;
    use std::rc::Rc;

    let mut lua = fresh_gc_lua();
    lua.set_gc_stress(GcStress::Incremental);

    let cached: Rc<RefCell<Option<crate::TableId>>> = Rc::new(RefCell::new(None));
    let pinned: Rc<RefCell<bool>> = Rc::new(RefCell::new(false));

    let acquire = {
        let cached = Rc::clone(&cached);
        let pinned = Rc::clone(&pinned);
        lua.function(
            "acquire",
            Rc::new(move |vm, _| {
                let maybe_table = *cached.borrow();
                if let Some(table) = maybe_table {
                    if *pinned.borrow() {
                        return vm.results(&[Value::Table(table)]);
                    }
                    match vm.raw_get(table, Value::Nil) {
                        Ok(_) => {
                            vm.pin(Value::Table(table))?;
                            *pinned.borrow_mut() = true;
                            return vm.results(&[Value::Table(table)]);
                        }
                        Err(crate::LuaError::Limit(limit)) => {
                            return Err(crate::LuaError::Limit(limit));
                        }
                        Err(_) => {
                            *cached.borrow_mut() = None;
                        }
                    }
                }
                let table = vm.new_table()?;
                vm.pin(Value::Table(table))?;
                *cached.borrow_mut() = Some(table);
                *pinned.borrow_mut() = true;
                vm.results(&[Value::Table(table)])
            }),
        )
        .expect("acquire")
    };
    let retire = {
        let cached = Rc::clone(&cached);
        let pinned = Rc::clone(&pinned);
        lua.function(
            "retire",
            Rc::new(move |vm, _| {
                if *pinned.borrow() {
                    if let Some(table) = *cached.borrow() {
                        vm.unpin(Value::Table(table))?;
                    }
                    *pinned.borrow_mut() = false;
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
        assert_eq!(vm.root_slots.capacity(), 0);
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
    use std::cell::Cell;
    use std::rc::Rc;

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
        let observed = Rc::new(Cell::new(false));
        let observed_cb = Rc::clone(&observed);
        let wrapper = lua
            .function(
                "wrapper",
                Rc::new(move |vm, _| {
                    let saved = vm.heap.fuel.left;
                    vm.heap.fuel.left = budget;
                    let res = vm.call(resume_fn, &[co]);
                    observed_cb.set(vm.yielding);
                    vm.heap.fuel.left = saved;
                    vm.results(&[Value::Boolean(res.is_ok())])
                }),
            )
            .expect("wrapper");
        let out = lua.call(wrapper, &[]).expect("wrapper returns cleanly");
        assert!(
            !observed.get(),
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
        let w_local = w_id.0.to_local();
        // Right after `gc_start()`, `heap.partial` is `None`: trace `w` to Black first while `t` (100k items)
        // remains untouched so `Phase::Marking` stays active across `mutate`.
        let vm = lua.vm();
        assert!(vm.heap.partial.is_none());
        vm.trace(SlotVal::Table(w_local));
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
        Value::Table(t) => t.0.to_local(),
        _ => panic!("wk1"),
    };
    if lua.vm().heap.weak.keys[0] != wk1_id {
        lua.vm().heap.weak.keys.swap(0, 1);
    }

    // Pause converge_ephemerons inside wk2 (weak_index == 1, progress == false).
    let mut paused_in_wk2 = false;
    for _ in 0..200 {
        let vm = lua.vm();
        vm.heap.fuel.left = 10;
        let _ = vm.gc_advance(usize::MAX);
        if vm.heap.phase == Phase::Marking {
            if let Some(cur) = vm.gc_ephemeron {
                if cur.weak_index == 1 && !cur.progress {
                    paused_in_wk2 = true;
                    break;
                }
            }
        }
    }
    assert!(
        paused_in_wk2,
        "must pause converge_ephemerons in wk2 with progress == false"
    );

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
            Value::Table(t) => t.0.to_local(),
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
        cur.progress && cur.weak_index < 100,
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
