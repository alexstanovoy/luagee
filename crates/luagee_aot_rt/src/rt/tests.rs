//! What no program can show for sure: how the state looks after memory ran out in the middle of something.

use luagee_core::wire::{TAG_STR, TAG_TABLE, encode_u124};
use luagee_core::{Limit, Limits};

use super::async_rt::Status;
use super::gc::Observers;
use super::value::NIL;
use super::{HOLLOW, Site, TableEntry, Thrown, Tm, UserData, Value, Vm, lib};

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
