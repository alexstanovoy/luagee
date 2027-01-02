//! What no program can show for sure: how the state looks after memory ran out in the middle of something.

use std::sync::{Arc, Mutex};

use luagee_core::wire::{TAG_STR, TAG_TABLE, encode_u124};
use luagee_core::{Limit, Limits};

use super::async_rt::Status;
use super::gc::Observers;
use super::value::NIL;
use super::{
    EVAL_PROGRAM, GLOBALS, HOLLOW, Site, TableEntry, TableReads, Thrown, Tm, UserData, Value, Vm,
    lib,
};

/// A state that may hold so many bytes more than it does.
fn with_room(room: isize) -> Vm {
    let mut vm = Vm::new(&HOLLOW, 0);
    give_room(&mut vm, room);
    vm
}

/// The ceiling is a quarter above the limit.
fn give_room(vm: &mut Vm, room: isize) {
    let limit = (vm.held() + room) * 4 / 5;
    vm.set_limits(&Limits::DEFAULT.with_memory(limit.unsigned_abs()));
}

fn function(library: &str, name: &str) -> Value {
    lib::function(library, name).expect("the library has it")
}

const LINE: Site = Site {
    chunk: 0,
    line: 1,
    names: (0, 0),
};

// --- errors --------------------------------------------------------------------------------------------------

#[test]
fn an_error_made_where_no_more_may_be_held_is_the_end_of_the_memory() {
    type Fail = fn(&mut Vm) -> Thrown;
    let cases: [(&str, Fail); 5] = [
        ("an overflow at a line", |vm| vm.at(Thrown, &LINE)),
        ("an overflow at none", |vm| vm.nowhere(Thrown)),
        ("a call of nothing", |vm| {
            let a = vm.args(&[NIL]).expect("room on the stack");
            vm.call(NIL, a).expect_err("nil is no function")
        }),
        ("an error of a caller", |vm| {
            let word = vm.str(b"word");
            vm.error_value(word, 3)
        }),
        ("a failed assertion", |vm| {
            let word = vm.str(b"word");
            vm.assertion(&[NIL, word], &LINE)
        }),
    ];
    for (name, fail) in cases {
        let mut vm = with_room(100_000);
        // Nobody asks about short texts.
        for i in 0..4u8 {
            vm.str(&[b'a' + i; 50_000]);
        }
        let thrown = fail(&mut vm);
        let thrown = vm.at(thrown, &LINE);
        assert_eq!(vm.caught(thrown), Err(Thrown), "{name}");
        assert_eq!(vm.ended(), Some(Limit::Memory), "{name}");
    }
}

// --- coroutines ----------------------------------------------------------------------------------------------

/// Begins a coroutine that gives thousands of values, with less and less room: at each place where that can fail.
fn coroutines_without_room(mut check: impl FnMut(&Vm, Value, bool)) {
    let rooms = (0..64).map(|i| i * 64).chain((1..64).map(|i| i << 12));
    for room in rooms {
        let mut vm = Vm::new(&HOLLOW, 0);
        let items = vm.table_of(&[super::TRUE; 7000]);
        let co = vm.new_thread(function("_G", "unpack")).expect("thread");
        let a = vm.args(&[items]).expect("room on the stack");
        vm.top = a.base + a.n;
        give_room(&mut vm, room);
        let outcome = vm.resume(co, a);
        assert!(
            outcome.is_ok() || vm.ended() == Some(Limit::Memory),
            "{room}"
        );
        check(&vm, co, outcome.is_ok());
    }
}

#[test]
fn a_coroutine_whose_values_find_no_room_is_over_and_holds_nothing() {
    let mut lost = 0;
    coroutines_without_room(|vm, co, fine| {
        assert_ne!(vm.status(co), Status::Active);
        if !fine && vm.status(co) == Status::Dead {
            lost += 1;
            assert_eq!(vm.x.threads[co.at()].size(), 0);
        }
    });
    assert!(lost > 0, "in no case were there values to lose");
}

#[test]
fn a_coroutine_that_finds_no_room_to_begin_nests_no_deeper_for_that() {
    let mut refused = 0;
    coroutines_without_room(|vm, co, fine| {
        refused += u32::from(!fine && vm.status(co) == Status::Suspended);
        assert_eq!((vm.depth, vm.x.nesting, vm.x.current), (0, 0, 0));
    });
    assert!(refused > 0, "in no case was there too little room to begin");
}

#[test]
fn a_refused_suspended_coroutine_drops_its_future_body_immediately() {
    // 1. Refusal due to stack overflow on a suspended coroutine that remains strongly referenced.
    let mut vm = Vm::new(&HOLLOW, 0);
    let co = vm.new_thread(function("_G", "pcall")).expect("thread");
    let a = vm
        .args(&[function("coroutine", "yield"), Value::int(7)])
        .expect("args");
    vm.top = a.base + a.n;
    let first = vm.resume(co, a).expect("no limit").expect("yields");
    assert_eq!(first, 1);
    assert_eq!(vm.status(co), Status::Suspended);
    assert!(vm.x.threads[co.at()].has_body());
    let code_bytes = vm.x.threads[co.at()].code as isize;
    assert!(code_bytes > 0);
    let _ = vm.str(b"stack overflow");
    let held_while_suspended = vm.held();

    // Push caller depth to the limit so resuming the suspended coroutine is refused with stack overflow.
    vm.depth = super::CALL_DEPTH;
    vm.stack_depth = super::STACK_LIMIT;
    let empty = vm.args(&[]).expect("empty args");
    vm.top = empty.base;
    let refused = vm.resume(co, empty).expect("stack overflow is a Lua error");
    assert!(refused.is_err(), "expected stack overflow refusal");
    assert_eq!(vm.status(co), Status::Dead);
    assert_eq!(vm.x.threads[co.at()].size(), 0);
    assert!(
        !vm.x.threads[co.at()].has_body(),
        "dead refused coroutine must drop its suspended future body immediately"
    );
    assert_eq!(
        vm.held(),
        held_while_suspended - code_bytes,
        "accounted memory must drop by the refused coroutine's code bytes"
    );
    // Keeping `co` strongly rooted across GC must still match exact measured accounting.
    vm.collect(&[co]).expect("collect");
    assert_eq!(vm.held(), vm.measure());

    // 2. Refusal due to transfer fuel exhaustion on a suspended coroutine.
    #[cfg(feature = "fuel")]
    {
        let mut vm2 = Vm::new(&HOLLOW, 0);
        let co2 = vm2.new_thread(function("_G", "pcall")).expect("thread");
        let a2 = vm2
            .args(&[function("coroutine", "yield"), Value::int(9)])
            .expect("args");
        vm2.top = a2.base + a2.n;
        let first2 = vm2.resume(co2, a2).expect("no limit").expect("yields");
        assert_eq!(first2, 1);
        assert!(vm2.x.threads[co2.at()].has_body());
        let held_while_suspended2 = vm2.held();

        // 64 transferred values require > 1 fuel; set fuel to 2 so resume's 1-unit entry passes and transfer traps.
        let many = vm2.args(&[Value::int(1); 64]).expect("many args");
        vm2.top = many.base + many.n;
        vm2.fuel.fill(2);
        let fuel_err = vm2.resume(co2, many);
        assert!(fuel_err.is_err(), "expected transfer fuel exhaustion");
        assert_eq!(vm2.status(co2), Status::Dead);
        assert_eq!(vm2.x.threads[co2.at()].size(), 0);
        assert!(
            !vm2.x.threads[co2.at()].has_body(),
            "fuel-aborted suspended coroutine must drop its future body immediately"
        );
        assert!(
            vm2.held() < held_while_suspended2,
            "accounted memory must drop when releasing the fuel-aborted coroutine"
        );
        vm2.collect(&[co2]).expect("collect");
        assert_eq!(vm2.held(), vm2.measure());
    }
}

// --- texts ---------------------------------------------------------------------------------------------------

#[test]
fn a_text_under_way_is_counted_until_the_work_on_it_ends_whichever_way() {
    for fails in [false, true] {
        let mut vm = with_room(1 << 20);
        vm.give_back();
        let before = vm.held();
        let outcome = vm.with_text(|vm, text| {
            vm.add(text, &[b'x'; 200_000])?;
            assert!(vm.held() >= before + 200_000);
            vm.with_text(|vm, other| vm.add(other, &[b'y'; 300_000]))?;
            assert_eq!(vm.held(), vm.measure());
            match fails {
                true => Err(vm.error("over")),
                false => Ok(text.len()),
            }
        });
        assert_eq!(outcome.is_err(), fails);
        assert_eq!(vm.held(), vm.measure());
        vm.give_back();
        assert!(vm.held() < before + 1_000, "{before} and {}", vm.held());
    }
}

#[test]
fn what_is_kept_for_the_next_text_goes_before_the_memory_is_said_to_be_gone() {
    let mut vm = with_room(4 << 20);
    let added = vm.with_text(|vm, text| vm.add(text, &[b'x'; 1_000_000]));
    assert_eq!(added, Ok(()));
    let left = vm.memory_left();
    assert_eq!(vm.admit(left + 1_000_000), Ok(()));
    assert_eq!(vm.held(), vm.measure());
    assert_eq!(vm.admit(vm.memory_left() + 1), Err(Thrown));
}

#[test]
fn a_text_grows_as_far_as_there_is_room_and_no_farther() {
    let mut vm = with_room(1_000_000);
    let ceiling = vm.held() + 1_000_000;
    let mut length = 0;
    let outcome = vm.with_text(|vm, text| {
        loop {
            vm.add(text, &[b'x'; 1_000])?;
            length = text.len();
            assert!(vm.held() <= ceiling);
        }
    });
    let outcome: Result<(), Thrown> = outcome;
    assert_eq!((outcome, vm.ended()), (Err(Thrown), Some(Limit::Memory)));
    assert!(length > 900_000, "{length}");
}

#[test]
fn a_text_with_many_strings_in_it_is_decoded_within_the_limit() {
    let mut text = vec![TAG_TABLE as u8 + 4];
    let size = |text: &mut Vec<u8>, n: u32| {
        let (bytes, count) = encode_u124(n);
        text.extend_from_slice(&bytes[..count]);
    };
    size(&mut text, 100_001);
    for i in 0..100_000 {
        size(&mut text, TAG_STR + 6);
        text.extend_from_slice(format!("{i:06}").as_bytes());
    }
    let mut vm = Vm::new(&HOLLOW, 0);
    let text = vm.str(&text);
    give_room(&mut vm, 3 << 20);
    let ceiling = vm.held() + (3 << 20);
    let a = vm.args(&[text]).expect("room on the stack");
    let decoded = vm.call(function("string.buffer", "decode"), a);
    assert_eq!((decoded, vm.ended()), (Err(Thrown), Some(Limit::Memory)));
    // The last arena may have grown by a part of itself.
    assert!(
        vm.held() < ceiling + (1 << 17),
        "{} of {ceiling}",
        vm.held()
    );
}

#[cfg(feature = "fuel")]
#[test]
fn a_text_with_many_values_in_it_is_decoded_no_farther_than_the_fuel_lasts() {
    let mut text = vec![TAG_TABLE as u8 + 4];
    let (bytes, count) = encode_u124(100_001);
    text.extend_from_slice(&bytes[..count]);
    text.extend_from_slice(&[luagee_core::wire::TAG_NIL as u8; 100_000]);
    let mut vm = Vm::new(&HOLLOW, 0);
    let text = vm.str(&text);
    let a = vm.args(&[text]).expect("room on the stack");
    let copied = 100_000 / 16 + 8 * 100_000 / 16;
    vm.fuel.fill(copied + 1_000);
    let decoded = vm.call(function("string.buffer", "decode"), a);
    assert_eq!(
        (decoded, vm.ended()),
        (Err(Thrown), Some(Limit::FuelPerCall))
    );
    assert!(vm.fuel.left() > -1_000, "{}", vm.fuel.left());
}

// --- amounts -------------------------------------------------------------------------------------------------

/// Bytes that no pointer can count: where the sum went round in a circle it looked like few.
#[test]
fn a_table_of_more_places_than_there_is_memory_is_refused() {
    let around = usize::MAX / size_of::<Value>() + 1;
    let entries = usize::MAX / (2 * size_of::<TableEntry>()) + 1;
    let mut vm = with_room(1 << 20);
    for (array, keys) in [(around, 0), (0, entries), (around, entries), (1 << 20, 0)] {
        assert_eq!(vm.table_with(array, keys), Err(Thrown), "{array}, {keys}");
        assert_eq!(vm.ended(), Some(Limit::Memory));
    }
    vm.allow_growth();
    assert!(vm.x.spare.allows::<Value>(1 << 10));
    assert!(!vm.x.spare.allows::<Value>(around));
    assert!(!vm.x.spare.allows::<Value>(1 << 20));
}

#[test]
fn a_long_string_is_canonical_on_creation_and_needs_no_copy_as_a_key() {
    let mut vm = Vm::new(&HOLLOW, 0);
    let long = vm.string(vec![b'x'; 1 << 20].into());
    let t = vm.new_table(0);
    // Tight room well below 1 MiB still allows keying by `long` because it is already interned.
    give_room(&mut vm, 1 << 16);
    assert_eq!(vm.put(t, long, Value::int(1)), Ok(()));
    let same = vm.string(vec![b'x'; 1 << 20].into());
    assert_eq!(same, long);
    assert_eq!(vm.get(t, same), Value::int(1));
    vm.set_limits(&Limits::DEFAULT);
    vm.collect(&[t, long]).expect("collect");
    assert_eq!(vm.held(), vm.measure());
    assert_eq!(vm.get(t, long), Value::int(1));
}

#[test]
fn the_index_of_strings_shrinks_when_most_of_them_are_gone() {
    let mut vm = Vm::new(&HOLLOW, 0);
    let kept = vm.str(b"some text that is kept");
    vm.x.roots.push(kept);
    for i in 0..100_000 {
        vm.str(format!("text number {i}").as_bytes());
    }
    let most = vm.x.interner.size();
    vm.collect(&[]).expect("nothing limits it");
    assert_eq!(vm.x.interner.size(), most);
    vm.give_back();
    assert!(
        vm.x.interner.size() < most / 100,
        "{} of {most}",
        vm.x.interner.size()
    );
    assert_eq!(vm.held(), vm.measure());
    // Whoever was in it is found, and so are the new ones.
    assert_eq!(vm.str(b"some text that is kept"), kept);
    let new = vm.str(b"another text");
    assert_eq!(vm.str(b"another text"), new);
}

// --- the collector -------------------------------------------------------------------------------------------

#[test]
fn a_weak_table_and_a_finalizer_nobody_told_of_wait_for_a_place_where_any_code_may_run() {
    let mut vm = Vm::new(&HOLLOW, 0);
    vm.x.observers = Observers::None;
    let (weak, meta, mode) = (vm.new_table(0), vm.new_table(0), vm.str(b"v"));
    let user = vm.new_user(meta.at() as u32, UserData::None, 0);
    let user = user.expect("room for a userdata");
    let finalizer = function("_G", "type");
    for (t, key, value) in [
        (meta, Tm::Mode.name(), mode),
        (meta, Tm::Gc.name(), finalizer),
        (weak, Value::int(1), user),
    ] {
        vm.put(t, key, value).expect("room in a table");
    }
    vm.set_meta(weak, meta);
    vm.fall_due();
    vm.tidy(&[weak]).expect("nothing fails");
    assert_eq!(vm.get(weak, Value::int(1)), user);
    assert!(vm.x.users[user.at()].finalize, "its finalizer has not run");
    assert_eq!(vm.x.observers, Observers::Found);
    vm.collect(&[weak]).expect("nothing fails");
    assert_eq!(vm.get(weak, Value::int(1)), NIL);
    assert!(!vm.x.users[user.at()].finalize, "its finalizer has run");
}

// --- native stack guard --------------------------------------------------------------------------------------

#[test]
fn adjust_stack_depth_tracks_remaining_headroom() {
    let mut vm = Vm::new(&HOLLOW, 0);
    let d_base = (u64::from(super::STACK_LIMIT - 100) << 32) | 42;
    // Disabled guard (unit == 0) leaves `d` untouched.
    assert_eq!(vm.adjust_stack_depth(d_base), d_base);

    if cfg!(target_family = "wasm") {
        return;
    }

    let unit = super::stack_unit_for(crate::host::CALL_STACK);
    assert!(unit > 0);
    let here = 0u8;
    let sp = std::ptr::from_ref(&here).addr();

    // Floor above current stack pointer (`left == 0`) overflows immediately even at `STACK_LIMIT`,
    // while preserving the low 32-bit logical call depth.
    vm.x.stack_floor = sp.saturating_add(4096);
    vm.x.stack_unit = unit;
    let d_at_limit = (u64::from(super::STACK_LIMIT) << 32) | 123;
    let adjusted = vm.adjust_stack_depth(d_at_limit);
    assert_eq!(adjusted as u32, 123);
    assert_eq!((adjusted >> 32) as u32, super::STACK_LIMIT + 1);

    // Partial headroom raises the upper half to match remaining units, and sufficient headroom
    // leaves `d` unchanged.
    vm.x.stack_floor = sp.saturating_sub(10 * unit + unit / 2);
    let raised = vm.adjust_stack_depth(d_base);
    assert_eq!(raised as u32, 42);
    assert!((raised >> 32) as u32 >= super::STACK_LIMIT - 10);
    assert!((raised >> 32) as u32 <= super::STACK_LIMIT);

    let d_near = (u64::from(super::STACK_LIMIT - 2) << 32) | 77;
    assert_eq!(vm.adjust_stack_depth(d_near), d_near);

    vm.x.stack_floor = 0;
    vm.x.stack_unit = 0;

    // `ensure_stack_floor` keeps an in-range outer floor on the same thread, replaces an
    // out-of-range floor, and `restore_stack_floor` restores the prior guard.
    let bytes = crate::host::stack_size(&Limits::DEFAULT.with_call_depth(200));
    let outer = vm.set_stack_floor(bytes, crate::host::CALL_STACK);
    let outer_floor = vm.x.stack_floor;
    assert_ne!(outer_floor, 0);
    let kept = vm.ensure_stack_floor(bytes, crate::host::CALL_STACK);
    assert_eq!(vm.x.stack_floor, outer_floor);
    vm.restore_stack_floor(kept);
    assert_eq!(vm.x.stack_floor, outer_floor);

    vm.x.stack_floor = 1;
    let replaced = vm.ensure_stack_floor(bytes, crate::host::CALL_STACK);
    assert_ne!(vm.x.stack_floor, 1);
    assert_ne!(vm.x.stack_floor, 0);
    vm.restore_stack_floor(replaced);
    assert_eq!(vm.x.stack_floor, 1);

    vm.restore_stack_floor(outer);
    assert_eq!(vm.x.stack_floor, 0);
    assert_eq!(vm.x.stack_unit, 0);
}

#[cfg(feature = "send")]
#[test]
fn ensure_stack_floor_replaces_other_thread_floor_and_restores_it() {
    if cfg!(target_family = "wasm") {
        return;
    }
    let mut vm = Vm::new(&HOLLOW, 0);
    let bytes = crate::host::stack_size(&Limits::DEFAULT.with_call_depth(200));
    let saved = vm.set_stack_floor(bytes, crate::host::CALL_STACK);
    let outer_floor = vm.x.stack_floor;
    let outer_thread = vm.x.stack_thread;
    assert_ne!(outer_floor, 0);
    assert_eq!(outer_thread, Some(std::thread::current().id()));

    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let inner_saved = vm.ensure_stack_floor(bytes, crate::host::CALL_STACK);
                assert_ne!(vm.x.stack_floor, 0);
                assert_eq!(vm.x.stack_thread, Some(std::thread::current().id()));
                assert_ne!(vm.x.stack_thread, outer_thread);
                vm.restore_stack_floor(inner_saved);
            })
            .join()
            .expect("scoped worker thread");
    });

    assert_eq!(vm.x.stack_floor, outer_floor);
    assert_eq!(vm.x.stack_thread, outer_thread);
    vm.restore_stack_floor(saved);
    assert_eq!(vm.x.stack_floor, 0);
    assert_eq!(vm.x.stack_unit, 0);
    assert_eq!(vm.x.stack_thread, None);
}

#[test]
fn host_stack_bytes_installs_tight_floor_and_direct_guard() {
    if cfg!(target_family = "wasm") {
        return;
    }
    let mut vm = Vm::new(&HOLLOW, 0);
    let high_depth = Limits::DEFAULT.with_call_depth(10_000);
    vm.set_limits(&high_depth);
    vm.x.host_stack_bytes = Some(16 << 20);
    vm.note_stack_top();

    let saved = vm.set_host_stack_floor(&high_depth);
    let floor = vm.x.stack_floor;
    assert_ne!(floor, 0);
    // Calling set_host_stack_floor from a deeper frame on the same thread still anchors from the top.
    #[inline(never)]
    fn deeper_floor(vm: &mut Vm, limits: &Limits) -> usize {
        let pad = std::hint::black_box([0u8; 64 << 10]);
        let g = vm.set_host_stack_floor(limits);
        let f = vm.x.stack_floor;
        vm.restore_stack_floor(g);
        std::hint::black_box(pad[0]);
        f
    }
    assert_eq!(deeper_floor(&mut vm, &high_depth), floor);
    // Tight host stack uses direct floor checking (stack_unit == 0) so deep non-overflowing
    // recursion is not prematurely capped by per-call CALL_STACK estimates.
    assert_eq!(vm.x.stack_unit, 0);
    assert!(!vm.stack_below_floor());

    let d_base = (u64::from(super::STACK_LIMIT - 500) << 32) | 42;
    assert_eq!(vm.adjust_stack_depth(d_base), d_base);

    // Nested ensure_host_stack_floor on the same thread preserves the outer floor.
    let nested = vm.ensure_host_stack_floor();
    assert_eq!(vm.x.stack_floor, floor);
    vm.restore_stack_floor(nested);
    assert_eq!(vm.x.stack_floor, floor);

    // Crossing the floor immediately signals overflow while preserving logical depth.
    let here = 0u8;
    let sp = std::ptr::from_ref(&here).addr();
    vm.x.stack_floor = sp.saturating_add(4096);
    assert!(vm.stack_below_floor());
    let overflowed = vm.adjust_stack_depth(d_base);
    assert_eq!(overflowed as u32, 42);
    assert_eq!((overflowed >> 32) as u32, super::STACK_LIMIT + 1);

    vm.restore_stack_floor(saved);
    assert_eq!(vm.x.stack_floor, 0);
    assert_eq!(vm.x.stack_unit, 0);
}

// --- slotted table scans -------------------------------------------------------------------------------------

static SLOTTED_LAYOUT: [Value; 2] = [Value::short(b"x"), Value::short(b"y")];
static SLOTTED_ORDER: [u16; 2] = [0, 1];
static SLOTTED_CLOSED: super::Program = super::Program {
    layouts: &[&[], &SLOTTED_LAYOUT],
    orders: &[&[], &SLOTTED_ORDER],
    order_caps: &[0, 4],
    ..super::empty_program(true)
};

#[cfg(feature = "open")]
static SLOTTED_WATCHED: super::facts::Watched = super::facts::Watched {
    facts: b"",
    minding: false,
    moded: &[],
    library: &[],
    promises: &[],
    code: b"",
    texts: 0,
    entries: &[],
};

#[cfg(feature = "open")]
static SLOTTED_LOADING: super::dynamic::Loading = super::dynamic::Loading::new(&SLOTTED_WATCHED);

#[cfg(feature = "open")]
static SLOTTED_OPEN: super::Program = super::Program {
    layouts: &[&[], &SLOTTED_LAYOUT],
    orders: &[&[], &SLOTTED_ORDER],
    order_caps: &[0, 4],
    loading: Some(&SLOTTED_LOADING),
    ..super::empty_program(true)
};

#[test]
fn slotted_table_isempty_and_isarray_scan_lazily_within_limit_closed() {
    let mut vm = Vm::new(&SLOTTED_CLOSED, 7);
    let t = vm.new_table(1);
    *vm.tables[t.at()].slot_mut(0) = Value::int(1);
    *vm.tables[t.at()].slot_mut(1) = Value::int(2);
    let mut keys = Vec::with_capacity(20_000);
    for i in 1..=20_000 {
        let k = vm.str(format!("k{i}").as_bytes());
        vm.put(t, k, Value::int(i)).expect("insert");
        keys.push(k);
    }

    // First slotted entry is live: must stop immediately after 1 visit even with limit=4.
    assert_eq!(vm.table_is_empty(t, 4), Some((false, 1)));
    assert_eq!(vm.table_is_array(t, 4), Some((false, 1)));

    // Clear both slots and first 100 hash entries: tight limit must terminate early with None.
    *vm.tables[t.at()].slot_mut(0) = NIL;
    *vm.tables[t.at()].slot_mut(1) = NIL;
    for &k in &keys[..100] {
        vm.put(t, k, NIL).expect("clear prefix");
    }
    assert_eq!(vm.table_is_empty(t, 64), None);
    assert_eq!(vm.table_is_array(t, 64), None);
    assert_eq!(vm.table_is_empty(t, 200), Some((false, 103)));
    assert_eq!(vm.table_is_array(t, 200), Some((false, 103)));

    // Clear all remaining keys and add contiguous array elements: array scan still bounded.
    for &k in &keys[100..] {
        vm.put(t, k, NIL).expect("clear rest");
    }
    vm.put_int(t, 1, Value::int(10)).expect("arr 1");
    vm.put_int(t, 2, Value::int(20)).expect("arr 2");
    assert_eq!(vm.table_is_empty(t, 4), Some((false, 1)));
    assert_eq!(vm.table_is_array(t, 128), None);
    assert_eq!(vm.table_is_array(t, 25_000), Some((true, 20_004)));
    vm.collect(&[t]).expect("collect");
    assert_eq!(vm.held(), vm.measure());
}

#[cfg(feature = "open")]
#[test]
fn slotted_table_isempty_and_isarray_scan_lazily_within_limit_open() {
    let mut vm = Vm::new(&SLOTTED_OPEN, 7);
    let t = vm.new_table(1);
    vm.put(t, Value::short(b"x"), Value::int(1))
        .expect("slot x");
    vm.put(t, Value::short(b"y"), Value::int(2))
        .expect("slot y");
    let mut keys = Vec::with_capacity(20_000);
    for i in 1..=20_000 {
        let k = vm.str(format!("k{i}").as_bytes());
        vm.put(t, k, Value::int(i)).expect("insert");
        keys.push(k);
    }

    // Even with 20,002 entries, repeated calls visit 1 slot each and allocate no temporary Vec.
    for _ in 0..4_000 {
        assert_eq!(vm.table_is_empty(t, 4), Some((false, 1)));
        assert_eq!(vm.table_is_array(t, 4), Some((false, 1)));
    }

    // Tombstone prefix + dead weak-key scrubbing must still count against `limit`.
    vm.put(t, Value::short(b"x"), NIL).expect("clear x");
    vm.put(t, Value::short(b"y"), NIL).expect("clear y");
    for &k in &keys[..100] {
        vm.put(t, k, NIL).expect("clear prefix");
    }
    let delta = vm.x.orders.scrub_dead_keys(t.at(), &keys[..50]);
    vm.x.count_aside_and_check(delta, &mut vm.debt);
    assert_eq!(vm.table_is_empty(t, 64), None);
    assert_eq!(vm.table_is_array(t, 64), None);
    assert_eq!(vm.table_is_empty(t, 200), Some((false, 103)));
    assert_eq!(vm.table_is_array(t, 200), Some((false, 103)));

    // Clearing all keys + adding contiguous array keys reports is_array=true only when limit suffices.
    for &k in &keys[100..] {
        vm.put(t, k, NIL).expect("clear rest");
    }
    vm.put_int(t, 1, Value::int(10)).expect("arr 1");
    vm.put_int(t, 2, Value::int(20)).expect("arr 2");
    assert_eq!(vm.table_is_empty(t, 4), Some((false, 1)));
    assert_eq!(vm.table_is_array(t, 128), None);
    assert_eq!(vm.table_is_array(t, 25_000), Some((true, 20_004)));
    vm.collect(&[t]).expect("collect");
    assert_eq!(vm.held(), vm.measure());
}

// --- thread text gc pacing -----------------------------------------------------------------------------------

#[test]
fn hasten_preserves_memory_invariant_without_overflow_or_underflow() {
    let mut vm = Vm::new(&HOLLOW, 0);
    let initial = vm.memory();
    let debt_before = vm.debt;

    // Non-positive values are no-ops.
    vm.hasten(0);
    vm.hasten(-4096);
    assert_eq!((vm.memory(), vm.debt), (initial, debt_before));

    // Normal positive shift advances debt and lowers base by the exact same amount.
    vm.hasten(8192);
    assert_eq!(vm.memory(), initial);
    assert_eq!(vm.debt, debt_before + 8192);

    // Extreme debt near isize::MAX clamps safely without overflowing or losing `base + debt`.
    vm.x.base = -100;
    vm.debt = isize::MAX - 32;
    let mem_high = vm.memory();
    vm.hasten(1024);
    assert_eq!(vm.debt, isize::MAX);
    assert_eq!(vm.memory(), mem_high);

    // Extreme base near isize::MIN clamps safely without underflowing or losing `base + debt`.
    vm.x.base = isize::MIN + 32;
    vm.debt = 100;
    let mem_low = vm.memory();
    vm.hasten(1024);
    assert_eq!(vm.x.base, isize::MIN);
    assert_eq!(vm.memory(), mem_low);
}

#[test]
fn suspendable_gsub_near_memory_limit_bounds_gc_collections() {
    fn alloc_junk_and_poll(vm: &mut Vm, _: Value, a: super::Args) -> super::R<usize> {
        let capture = vm.arg(a, 0);
        for _ in 0..3 {
            let junk = vm.new_table(0);
            vm.put_int(junk, 1, capture)?;
        }
        vm.tidy(&[])?;
        let out = vm.str(b"b");
        vm.ret(a, &[out])
    }

    let limit = 8usize << 20;
    let mut vm = Vm::new(&HOLLOW, 0);
    vm.set_limits(&Limits::DEFAULT.with_memory(limit));

    let keep = vm.new_table(0);
    vm.x.roots.push(keep);
    let mut n = 0i64;
    // Fill live heap right below the memory limit so transient garbage quickly crosses `limit`
    // (`vm.is_over() == true`) while staying comfortably inside the 1.25x ceiling.
    let target = (limit as isize) - (48 << 10);
    loop {
        while vm.held() < target {
            for _ in 0..32 {
                n += 1;
                let row = vm.new_table(0);
                vm.put_int(row, 1, Value::int(n)).expect("row");
                vm.put_int(keep, n, row).expect("keep");
            }
            if vm.debt > 0 {
                vm.collect(&[]).expect("fill collect");
            }
        }
        vm.collect(&[]).expect("settle collect");
        if vm.held() >= (limit as isize) - (96 << 10) {
            break;
        }
    }
    assert!(
        vm.held() <= limit as isize,
        "live heap {} exceeded limit {limit}",
        vm.held()
    );
    assert!(
        vm.held() >= (limit as isize) - (96 << 10),
        "live heap {} was not near limit {limit}",
        vm.held()
    );

    let cb = vm.new_func(super::Func::new(
        alloc_junk_and_poll,
        super::spill,
        super::NATIVE + 1,
    ));
    let source = vm.str(&vec![b'a'; 300]);
    let pattern = vm.str(b"a");
    let co = vm
        .new_thread(function("string", "gsub"))
        .expect("gsub thread");
    let a = vm.args(&[source, pattern, cb]).expect("args");
    vm.top = a.base + a.n;

    let rounds_before = vm.x.round;
    let outcome = vm.resume(co, a);
    let rounds_after = vm.x.round;
    let collections = rounds_after.wrapping_sub(rounds_before);

    let n_res = outcome
        .expect("gsub near memory limit should not hit fatal limit")
        .expect("gsub near memory limit should complete without Lua error");
    assert_eq!(n_res, 2);
    let [replaced, count] = vm.results::<2>(a, n_res);
    assert_eq!(count, Value::int(300));
    assert_eq!(vm.str_len(replaced), 300);
    assert!(
        vm.is_over() || collections > 0,
        "expected transient garbage to cross limit without thrashing (held={}, limit={limit})",
        vm.held()
    );
    assert!(
        collections <= 4,
        "suspendable gsub near memory limit triggered {collections} unpaid GC collections (expected <= 4)"
    );

    vm.collect(&[]).expect("final collect");
    assert_eq!(vm.held(), vm.measure());
}

#[test]
fn str_rep_refuses_allocation_exceeding_memory_limit() {
    let mut vm = Vm::new(&HOLLOW, 0);
    let limit = 256usize << 10;
    vm.set_limits(&Limits::DEFAULT.with_memory(limit));
    let unit = vm.str(b"x");
    let empty = vm.str(b"");
    let res = vm.str_rep(unit, 1_000_000, empty);
    assert!(
        res.is_err(),
        "string.rep exceeding Limits::memory must fail before allocating"
    );
    assert_eq!(vm.ended(), Some(Limit::Memory));
    assert!(
        vm.held() <= (limit as isize) * 5 / 4,
        "held {} exceeded memory ceiling for limit {limit}",
        vm.held()
    );
}

#[test]
fn find_plain_does_not_oom_when_needle_exceeds_haystack() {
    let mut vm = Vm::new(&HOLLOW, 0);
    let limit = 512usize << 10;
    vm.set_limits(&Limits::DEFAULT.with_memory(limit));
    // 128 KiB needle fits in the 512 KiB VM, but a 128 KiB * 8 = 1 MiB KMP table would exceed ceiling.
    let needle = vm.str(&vec![b'n'; 128 << 10]);
    let haystack = vm.str(b"a");
    let found = vm.find_plain(haystack, needle, 0);
    assert_eq!(
        found,
        Ok(None),
        "plain find with needle longer than haystack must return None without KMP OOM (ended={:?})",
        vm.ended()
    );
}

#[test]
fn xpcall_zero_args_reports_bad_argument_1_sync_and_async() {
    let mut vm = Vm::new(&HOLLOW, 0);
    let xpcall_fn = function("_G", "xpcall");

    // Sync path: xpcall() with 0 args.
    let a = vm.args(&[]).expect("args");
    vm.top = a.base;
    let err = vm.call(xpcall_fn, a).expect_err("xpcall() must fail");
    let caught = vm.caught(err).expect("caught");
    let msg = vm.uncaught(caught);
    assert!(
        msg.contains("bad argument #1") && msg.contains("value expected"),
        "sync xpcall() expected bad argument #1 (value expected), got: {msg}"
    );

    // Async/coroutine path: coroutine.resume(coroutine.create(xpcall)).
    let co = vm.new_thread(xpcall_fn).expect("thread");
    let a = vm.args(&[]).expect("args");
    vm.top = a.base;
    let res = vm.resume(co, a).expect("resume did not hit hard limit");
    let err_val = res.expect_err("coroutine xpcall() must fail");
    let msg = vm.uncaught(err_val);
    assert!(
        msg.contains("bad argument #1") && msg.contains("value expected"),
        "async xpcall() expected bad argument #1 (value expected), got: {msg}"
    );
}

#[cfg(feature = "fuel")]
#[test]
fn collectgarbage_invalid_long_option_charges_no_copy_fuel() {
    let mut vm = Vm::new(&super::EVAL_PROGRAM, 0);
    let gc_fn = function("_G", "collectgarbage");
    let opt = vm.str(&vec![b'z'; 16_384]);
    let a = vm.args(&[opt]).expect("args");
    vm.top = a.base + a.n;
    vm.fuel.fill(50);
    let err = vm
        .call(gc_fn, a)
        .expect_err("invalid collectgarbage option must fail");
    assert_eq!(
        vm.ended(),
        None,
        "must be a runtime arg error, not fuel limit"
    );
    assert_eq!(
        vm.fuel.left(),
        50,
        "invalid collectgarbage option must not copy or burn fuel proportional to string length"
    );
    let caught = vm.caught(err).expect("caught");
    let msg = vm.uncaught(caught);
    assert!(msg.contains("invalid option"), "unexpected error: {msg}");
}

#[cfg(feature = "fuel")]
#[test]
fn assert_numeric_message_fuel_exhaustion_is_uncatchable_by_pcall() {
    let mut vm = Vm::new(&super::EVAL_PROGRAM, 0);
    let pcall_fn = function("_G", "pcall");
    let assert_fn = function("_G", "assert");
    let a = vm
        .args(&[assert_fn, super::FALSE, Value::num(1e-300)])
        .expect("args");
    vm.top = a.base + a.n;
    // Enough for pcall entry (1), far less than default_format_fuel(1e-300) (~130).
    vm.fuel.fill(5);
    let res = vm.call(pcall_fn, a);
    assert!(
        res.is_err(),
        "pcall(assert, false, 1e-300) must not catch fuel exhaustion during number formatting"
    );
    assert_eq!(vm.ended(), Some(Limit::FuelPerCall));
}

#[test]
fn plain_find_admits_eight_bytes_per_needle_byte() {
    let needle_len = 8192usize;
    let needle_bytes = vec![b'a'; needle_len];
    let mut hay_bytes = vec![b'x'; 512];
    hay_bytes.extend_from_slice(&needle_bytes);
    hay_bytes.extend_from_slice(&[b'y'; 512]);

    // Room strictly above `4 * needle_len` (32-bit pointer width) yet strictly below `8 * needle_len`.
    let mut vm = Vm::new(&HOLLOW, 0);
    let hay = vm.str(&hay_bytes);
    let needle = vm.str(&needle_bytes);
    give_room(&mut vm, (needle_len * 6) as isize);
    assert!(
        vm.memory_left() > needle_len * 4 && vm.memory_left() < needle_len * 8,
        "unexpected memory_left={}",
        vm.memory_left()
    );
    assert_eq!(vm.find_plain(hay, needle, 0), Err(Thrown));
    assert_eq!(vm.ended(), Some(Limit::Memory));

    // Same check for `find_plain_bytes`.
    let mut vm = Vm::new(&HOLLOW, 0);
    let hay = vm.str(&hay_bytes);
    give_room(&mut vm, (needle_len * 6) as isize);
    assert!(
        vm.memory_left() > needle_len * 4 && vm.memory_left() < needle_len * 8,
        "unexpected memory_left={}",
        vm.memory_left()
    );
    assert_eq!(vm.find_plain_bytes(hay, &needle_bytes, 0), Err(Thrown));
    assert_eq!(vm.ended(), Some(Limit::Memory));

    // With room above `8 * needle_len`, both forms succeed and find the exact offset.
    let mut vm = Vm::new(&HOLLOW, 0);
    let hay = vm.str(&hay_bytes);
    let needle = vm.str(&needle_bytes);
    give_room(&mut vm, (needle_len * 9) as isize);
    assert!(vm.memory_left() >= needle_len * 8);
    assert_eq!(vm.find_plain(hay, needle, 0), Ok(Some(512)));
    assert_eq!(vm.find_plain_bytes(hay, &needle_bytes, 0), Ok(Some(512)));
}

// --- observed missing reads ----------------------------------------------------------------------------------

#[test]
fn index_metamethod_roots_key_on_stack_regardless_of_observer() {
    use std::sync::atomic::{AtomicIsize, Ordering};

    static PEAK_HELD: AtomicIsize = AtomicIsize::new(0);

    fn collect_inside_index(vm: &mut Vm, _: Value, a: super::Args) -> super::R<usize> {
        // Clear the parameter slot so only `Vm::finish`'s dedicated stack slot roots the key.
        vm.stack[a.base + 1] = NIL;
        vm.collect(&[])?;
        vm.set_stress(true);
        vm.collect(&[])?;
        PEAK_HELD.store(vm.held(), Ordering::SeqCst);
        vm.set_stress(false);
        vm.ret(a, &[NIL])
    }

    let run_once = |observe: bool| -> (isize, isize, Vec<Vec<u8>>) {
        let told: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
        let mut vm = Vm::new(&HOLLOW, 0);
        let mt = vm.new_table(0);
        let handler = vm.new_func(super::Func::new(
            collect_inside_index,
            super::spill,
            super::NATIVE + 1,
        ));
        vm.put(mt, Tm::Index.name(), handler).expect("set __index");
        vm.set_meta(GLOBALS, mt);
        if observe {
            let observer = Arc::clone(&told);
            vm.x.table_reads = Some(Box::new(TableReads {
                tables: vec![GLOBALS],
                generation: 1,
                observer: Arc::new(move |_, key| {
                    observer.lock().expect("no panic").push(key.to_vec());
                }),
                reporting: std::cell::Cell::default(),
            }));
        }
        vm.collect(&[]).expect("baseline collect");
        let before = vm.held();
        let long_key = vm.str(&[b'k'; 100_000]);
        PEAK_HELD.store(0, Ordering::SeqCst);
        assert_eq!(vm.index(GLOBALS, long_key, &LINE), Ok(NIL));
        let peak = PEAK_HELD.load(Ordering::SeqCst);
        assert!(peak >= before + 100_000, "stack slot must root key");
        vm.collect(&[]).expect("collect after finish");
        let after = vm.held();
        assert_eq!(after, vm.measure());
        assert!(
            after < before + 100_000,
            "key must be released after finish"
        );
        let reports = std::mem::take(&mut *told.lock().expect("no panic"));
        (peak - before, after - before, reports)
    };

    let (peak_plain, after_plain, reports_plain) = run_once(false);
    let (peak_obs, after_obs, reports_obs) = run_once(true);
    assert_eq!(peak_obs, peak_plain, "observer must not change live roots");
    assert_eq!(
        after_obs, after_plain,
        "observer must not change post-GC memory"
    );
    assert!(reports_plain.is_empty());
    assert_eq!(reports_obs, [vec![b'k'; 100_000]]);
}

#[test]
fn index_metamethod_unwind_pops_stack_slot_and_drops_slab_entry() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    fn panic_inside_index(_: &mut Vm, _: Value, _: super::Args) -> super::R<usize> {
        panic!("intentional panic inside __index");
    }

    let mut vm = Vm::new(&HOLLOW, 0);
    let mt = vm.new_table(0);
    let panicker = vm.new_func(super::Func::new(
        panic_inside_index,
        super::spill,
        super::NATIVE + 1,
    ));
    vm.put(mt, Tm::Index.name(), panicker).expect("set __index");
    vm.set_meta(GLOBALS, mt);
    vm.set_table_reads(&[crate::host::TableId(GLOBALS)], Some(Arc::new(|_, _| {})));
    vm.collect(&[]).expect("baseline");
    let before = vm.held();
    let top_before = vm.top;
    let key = vm.str(&[b'p'; 100_000]);
    let unwound = catch_unwind(AssertUnwindSafe(|| vm.index(GLOBALS, key, &LINE)));
    assert!(unwound.is_err(), "panic must unwind through Vm::finish");
    assert_eq!(
        vm.top, top_before,
        "key stack slot must be popped on unwind"
    );
    assert!(
        vm.x.in_flight_misses.is_empty(),
        "in-flight slab entry must be dropped on unwind"
    );
    vm.collect(&[]).expect("collect after unwind");
    assert!(
        vm.held() < before + 100_000,
        "unwound key must be collected with zero leak"
    );
    assert_eq!(vm.held(), vm.measure());
}

#[test]
fn observed_read_sweep_clears_dead_tables_and_handles_trimmed_arena() {
    let told: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    let mut vm = Vm::new(&HOLLOW, 0);
    for _ in 0..512 {
        let _ = vm.new_table(0);
    }
    let tail = vm.new_table(0);
    let tail_idx = tail.at();
    let observer = Arc::clone(&told);
    vm.set_table_reads(
        &[crate::host::TableId(GLOBALS), crate::host::TableId(tail)],
        Some(Arc::new(move |_, key| {
            observer.lock().expect("no panic").push(key.to_vec());
        })),
    );
    let k_dead = vm.str(b"dead_table_key");
    let k_live = vm.str(b"live_table_key");
    let dead_miss = vm
        .capture_observed_miss(vm.missing_namespace(tail), k_dead)
        .expect("dead watched");
    let live_miss = vm
        .capture_observed_miss(vm.missing_namespace(GLOBALS), k_live)
        .expect("live watched");

    // Collect without rooting `tail` (keeping keys rooted as `Vm::finish` does) and trim arena.
    vm.collect(&[k_dead, k_live]).expect("first collect");
    vm.give_back();
    assert!(vm.tables.len() <= tail_idx, "tail table slot was trimmed");
    assert_eq!(
        vm.x.table_reads.as_ref().expect("reads").tables,
        vec![GLOBALS]
    );
    assert!(vm.x.in_flight_misses.any_swept());
    assert!(vm.x.in_flight_misses.any_live());

    // A second collection while `tail_idx >= vm.tables.len()` must never panic out of bounds.
    vm.collect(&[k_dead, k_live])
        .expect("second collect after trim");

    // Replace observer watching `GLOBALS` only: swept miss must not fire; live miss must fire.
    let observer2 = Arc::clone(&told);
    vm.set_table_reads(
        &[crate::host::TableId(GLOBALS)],
        Some(Arc::new(move |_, key| {
            observer2.lock().expect("no panic").push(key.to_vec());
        })),
    );
    vm.finish_observed_miss(dead_miss, true);
    vm.finish_observed_miss(live_miss, true);
    assert_eq!(
        *told.lock().expect("no panic"),
        [b"live_table_key".to_vec()]
    );
    assert!(vm.x.in_flight_misses.is_empty());
}

#[test]
fn observed_read_slab_rejects_stale_handles_and_compacts() {
    let told: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    let mut vm = Vm::new(&HOLLOW, 0);
    let observer = Arc::clone(&told);
    vm.set_table_reads(
        &[crate::host::TableId(GLOBALS)],
        Some(Arc::new(move |_, key| {
            observer.lock().expect("no panic").push(key.to_vec());
        })),
    );
    let watched = vm.missing_namespace(GLOBALS);
    let key = vm.str(b"k");

    // 1. Oldest-first completion of 10,000 misses exercises swap_remove dense/sparse fixups.
    let count = 10_000usize;
    let mut misses = Vec::with_capacity(count);
    for _ in 0..count {
        misses.push(vm.capture_observed_miss(watched, key).expect("capture"));
    }
    assert_eq!(vm.x.in_flight_misses.len(), count);
    for miss in misses {
        vm.finish_observed_miss(miss, false);
    }
    assert!(vm.x.in_flight_misses.is_empty());

    // 2. Clearing the slab + slot reuse must never misidentify stale handles.
    let k_parked = vm.str(b"parked_key");
    let k_fresh = vm.str(b"fresh_key");
    let parked_miss = vm.capture_observed_miss(watched, k_parked).expect("parked");
    vm.x.in_flight_misses.clear();
    let fresh_miss = vm.capture_observed_miss(watched, k_fresh).expect("fresh");
    assert_eq!(vm.x.in_flight_misses.len(), 1);

    // Finishing the stale parked handle must still report its key without removing `fresh_miss`.
    vm.finish_observed_miss(parked_miss, true);
    assert_eq!(
        vm.x.in_flight_misses.len(),
        1,
        "stale handle must not remove newly allocated occupant of reused slot"
    );
    vm.finish_observed_miss(fresh_miss, true);
    assert!(vm.x.in_flight_misses.is_empty());
    assert_eq!(
        *told.lock().expect("no panic"),
        [b"parked_key".to_vec(), b"fresh_key".to_vec()]
    );

    // 3. Shrinking a mostly-vacant sparse slab preserves live slot indices cleanly.
    let mut sparse = Vec::with_capacity(2_000);
    for _ in 0..2_000 {
        sparse.push(vm.capture_observed_miss(watched, k_fresh).expect("sparse"));
    }
    let keep = sparse.remove(0);
    for m in sparse {
        vm.finish_observed_miss(m, false);
    }
    assert_eq!(vm.x.in_flight_misses.len(), 1);
    vm.give_back();
    let reused = vm.capture_observed_miss(watched, k_parked).expect("reused");
    assert_eq!(vm.x.in_flight_misses.len(), 2);
    vm.finish_observed_miss(keep, false);
    vm.finish_observed_miss(reused, false);
    assert!(vm.x.in_flight_misses.is_empty());
}

#[test]
fn observed_read_table_sweep_work_is_linear_in_active_misses() {
    let mut vm = Vm::new(&HOLLOW, 0);
    vm.set_table_reads(&[crate::host::TableId(GLOBALS)], Some(Arc::new(|_, _| {})));
    let watched = vm.missing_namespace(GLOBALS);
    let key = vm.str(b"sweep_key");

    // 2,000 active misses + 10,000 dead tables -> 1 linear pass of 2,000 (never 20,000,000).
    let open_misses = 2_000usize;
    let mut misses = Vec::with_capacity(open_misses);
    for _ in 0..open_misses {
        misses.push(vm.capture_observed_miss(watched, key).expect("miss"));
    }
    for _ in 0..10_000 {
        let _ = vm.new_table(0);
    }
    let (tv0, thv0) = vm.x.in_flight_misses.sweep_visits();
    vm.collect(&[key]).expect("collect dead tables");
    let (tv1, thv1) = vm.x.in_flight_misses.sweep_visits();
    assert_eq!(tv1 - tv0, open_misses, "table sweep must be O(active)");
    assert_eq!(thv1 - thv0, open_misses, "thread sweep must be O(active)");
    for m in misses {
        vm.finish_observed_miss(m, false);
    }
    assert!(vm.x.in_flight_misses.is_empty());
}

#[test]
fn observed_read_dead_thread_sweep_work_is_linear_in_active_misses() {
    let mut vm = Vm::new(&HOLLOW, 0);
    vm.set_table_reads(&[crate::host::TableId(GLOBALS)], Some(Arc::new(|_, _| {})));
    let watched = vm.missing_namespace(GLOBALS);
    let key = vm.str(b"sweep_key");

    // 4,000 dead coroutines + 100 live coroutines -> 1 linear pass of 4,100 (never O(dead * open)).
    let (dead_cos, live_cos) = (4_000usize, 100usize);
    let mut live_roots = Vec::with_capacity(live_cos + 1);
    live_roots.push(key);
    let mut live_misses = Vec::with_capacity(live_cos);
    let prev = vm.x.current;
    for i in 0..(dead_cos + live_cos) {
        let co = vm.new_thread(function("_G", "type")).expect("coroutine");
        vm.x.current = co.at() as u32;
        let miss = vm.capture_observed_miss(watched, key).expect("co miss");
        if i < live_cos {
            live_roots.push(co);
            live_misses.push(miss);
        }
    }
    vm.x.current = prev;

    let (tv0, thv0) = vm.x.in_flight_misses.sweep_visits();
    vm.collect(&live_roots).expect("collect dead coroutines");
    let (tv1, thv1) = vm.x.in_flight_misses.sweep_visits();
    assert_eq!(tv1 - tv0, dead_cos + live_cos, "table sweep must be linear");
    assert_eq!(
        thv1 - thv0,
        dead_cos + live_cos,
        "dead-thread pruning must visit each active miss once, not once per dead thread"
    );
    assert_eq!(vm.x.in_flight_misses.len(), live_cos);

    // Subsequent collection visits only the 100 surviving misses, never the 4,000 freed slots.
    let (tv2, thv2) = vm.x.in_flight_misses.sweep_visits();
    vm.collect(&live_roots).expect("collect surviving");
    let (tv3, thv3) = vm.x.in_flight_misses.sweep_visits();
    assert_eq!(tv3 - tv2, live_cos, "vacant slab slots must not be scanned");
    assert_eq!(
        thv3 - thv2,
        live_cos,
        "vacant slab slots must not be scanned"
    );

    for m in live_misses {
        vm.finish_observed_miss(m, false);
    }
    assert!(vm.x.in_flight_misses.is_empty());
}

// --- the calls under way -------------------------------------------------------------------------------------

#[test]
fn the_lists_of_calls_are_counted_whenever_they_grow_and_only_then() {
    let mut vm = Vm::new(&EVAL_PROGRAM, 0);
    let lua = vm.new_func(super::Func::new(super::call::unset, super::spill, 0));
    let library = function("_G", "print");
    vm.collect(&[lua]).expect("little is held");
    assert_eq!(vm.held(), vm.measure());
    let rest = vm.held();
    let mut sizes = vec![0];
    // Runs of either kind: the list of Lua functions grows at other calls than the list of all.
    for i in 0..1000 {
        vm.trace_call(if i / 7 % 3 == 0 { library } else { lua }, &LINE);
        assert_eq!(vm.held(), vm.measure(), "after call {i}");
        let size = vm.held() - rest;
        if sizes.last() != Some(&size) {
            sizes.push(size);
        }
    }
    let lists = |calls: isize, lua_calls: isize| 32 * calls + 4 * lua_calls;
    assert_eq!(sizes[..4], [0, lists(4, 0), lists(8, 0), lists(8, 4)]);
    assert_eq!(sizes.last(), Some(&lists(1024, 1024)));

    for _ in 0..1000 {
        vm.trace_return();
    }
    vm.trace_call(lua, &LINE);
    assert_eq!(vm.held() - rest, lists(1024, 1024), "the room is kept");
    assert_eq!(vm.held(), vm.measure());
}

#[test]
fn a_list_of_calls_that_grows_past_the_limit_makes_a_collection_due() {
    let mut vm = Vm::new(&EVAL_PROGRAM, 0);
    vm.set_limits(&Limits::DEFAULT.with_memory(Limits::MIN_MEMORY));
    let library = function("_G", "print");
    let calls = (0..).take_while(|_| {
        vm.trace_call(library, &LINE);
        vm.poll(&[]).is_ok()
    });
    let most = Limits::MIN_MEMORY / 32;
    assert!(
        calls.count() <= most,
        "no more calls than there is room for"
    );
}

#[cfg(feature = "open")]
#[test]
fn loaded_unit_spares_stay_bounded_under_deep_recursion() {
    let mut vm = Vm::new(&EVAL_PROGRAM, 0);
    let src = b"
        local function rec(n)
            if n <= 0 then return 0 end
            return rec(n - 1) + 1
        end
        return rec(64)
    ";
    let name = vm.str(b"=bounded_spares");
    let loaded = (super::dynamic::Loading::new(&EMPTY_WATCHED).load)(&mut vm, src, name)
        .expect("load succeeds")
        .unwrap_or_else(|fault| panic!("valid lua: {}", fault.message));
    let unit_val = vm.funcs[loaded.at()].up[0];
    let a = vm.args(&[]).expect("args");
    let n = vm.call(loaded, a).expect("call succeeds");
    assert_eq!(n, 1);
    assert_eq!(vm.stack[a.base].f(), 64.0);
    let super::UserData::Unit(_, spares) = &vm.x.users[unit_val.at()].data else {
        panic!("expected UserData::Unit");
    };
    assert!(
        spares.len() <= super::dynamic::MAX_SPARES,
        "spares grew past cap: {} > {}",
        spares.len(),
        super::dynamic::MAX_SPARES
    );
    assert!(
        !spares.is_empty(),
        "unit handles should be returned to spares"
    );
    vm.collect(&[loaded]).expect("collect");
    assert_eq!(vm.held(), vm.measure());
}

#[cfg(feature = "open")]
static EMPTY_WATCHED: super::facts::Watched = super::facts::Watched {
    facts: &[],
    minding: false,
    moded: &[],
    library: &[],
    promises: &[],
    code: &[],
    texts: 0,
    entries: &[],
};
