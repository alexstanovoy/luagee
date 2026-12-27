use super::{
    BUFFER_BASE_BYTES, StringBuffer, buf_append_bytes, buf_mut, buf_prepare_write, buf_ref,
    prepare_dict, serialize_get,
};
use crate::stdlib::wire;
use crate::table::Table;
use crate::value::SlotVal;
use crate::{Keys, Limit, Limits, Lua, LuaError, Value};

#[test]
fn rejects_unaddressable_capacity_before_allocating_or_charging_copy_fuel() {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_memory(usize::MAX)
            .with_string_length(usize::MAX),
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let result = lua
        .exec("buffer", b"return require('string.buffer').new()")
        .expect("empty buffer");
    let Value::Userdata(id) = result[0] else {
        panic!("expected a buffer");
    };
    let vm = lua.vm();
    vm.heap.fuel.left = 0;
    assert!(matches!(
        buf_prepare_write(vm, id.0.to_local(), isize::MAX as usize + 1),
        Err(LuaError::Limit(Limit::Memory))
    ));
    let mut bounded = Lua::new(
        Limits::DEFAULT.with_string_length(usize::MAX),
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let bounded_buf = bounded
        .exec("buffer", b"return require('string.buffer').new()")
        .expect("empty buffer");
    let Value::Userdata(bounded_id) = bounded_buf[0] else {
        panic!("expected a buffer");
    };
    let bvm = bounded.vm();
    bvm.heap.fuel.left = 0;
    assert!(matches!(
        buf_prepare_write(bvm, bounded_id.0.to_local(), isize::MAX as usize),
        Err(LuaError::Limit(Limit::Memory))
    ));
}

#[test]
fn grows_to_the_exact_size_when_doubling_exceeds_the_memory_ceiling() {
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let vm = lua.vm();
    let id = vm
        .heap
        .new_userdata_charged(
            Box::new(StringBuffer::new(None, None)),
            None,
            BUFFER_BASE_BYTES,
        )
        .expect("empty buffer");
    vm.heap.fuel.left = 10;
    buf_prepare_write(vm, id, 32).expect("initial capacity");
    let memory = vm.heap.memory;
    let spare = vm.heap.room_to_ceiling() - 1;
    vm.heap
        .add_transient(spare)
        .expect("leave one byte of heap room");
    assert!(matches!(
        buf_prepare_write(vm, id, 34),
        Err(LuaError::Limit(Limit::Memory))
    ));
    assert_eq!(vm.heap.memory, memory);
    buf_prepare_write(vm, id, 33).expect("one extra byte fits");
    assert_eq!(buf_ref(vm, id).charged_cap, 33);
    assert_eq!(vm.heap.memory, memory + 1);

    vm.heap.release_transient(2);
    buf_prepare_write(vm, id, 34).expect("one extra byte fits with headroom");
    assert_eq!(buf_ref(vm, id).charged_cap, 34);
    assert_eq!(vm.heap.memory, memory + 2);

    vm.heap.release_transient(33);
    buf_prepare_write(vm, id, 35).expect("doubling fits exactly");
    assert_eq!(buf_ref(vm, id).charged_cap, 68);
    assert_eq!(vm.heap.memory, memory + 36);
}

#[test]
fn compaction_charges_before_moving_live_bytes() {
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let vm = lua.vm();
    let id = vm
        .heap
        .new_userdata_charged(
            Box::new(StringBuffer::new(None, None)),
            None,
            BUFFER_BASE_BYTES,
        )
        .expect("empty buffer");
    vm.heap.fuel.left = 10;
    buf_append_bytes(vm, id, b"0123456789abcdefghijklmnopqrstuv").expect("fill buffer");
    buf_mut(vm, id).read = 4;

    vm.heap.fuel.left = 0;
    buf_prepare_write(vm, id, 4).expect("in-place compaction is zero-fuel under Model A+");
    assert_eq!(vm.heap.fuel.left, 0);
    assert_eq!(buf_ref(vm, id).read, 0);
    assert_eq!(buf_ref(vm, id).readable(), b"456789abcdefghijklmnopqrstuv");
}

#[test]
fn zero_based_wire_reserves_hash_storage_for_slot_zero() {
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let vm = lua.vm();
    for (wire, hash_slots) in [
        (&b"\x0a\x01\x00"[..], 1),
        (&b"\x0a\x00"[..], 0),
        (&b"\x0c\x01"[..], 0),
    ] {
        vm.heap.fuel.left = 100;
        let mut pos = 0;
        let SlotVal::Table(table) =
            serialize_get(vm, wire, &mut pos, None, None, wire::DEPTH).expect("table wire")
        else {
            panic!("expected a table");
        };
        assert_eq!(pos, wire.len());
        assert_eq!(
            Some(vm.heap.table(table).bytes()),
            Table::planned_bytes(0, hash_slots)
        );
    }
}

#[test]
fn truncated_table_is_rejected_before_reserving_storage() {
    let mut lua = Lua::new_empty(
        Limits::DEFAULT,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let vm = lua.vm();
    vm.heap.fuel.left = 100;
    let tables = vm.heap.tables.live();
    let result = serialize_get(vm, b"\x0a\x01", &mut 0, None, None, wire::DEPTH);
    assert!(result.is_err(), "missing slot-zero value");
    assert_eq!(vm.heap.tables.live(), tables);
}

#[test]
fn empty_wire_table_does_not_reserve_a_hash_key_root() {
    let decode = |roots| {
        let mut lua = Lua::new_empty(
            Limits::DEFAULT,
            Keys {
                hash: [1, 2],
                random: 3,
            },
        )
        .expect("lua");
        let mut vm = lua.vm().root_guard();
        for _ in 0..roots {
            vm.push_root(SlotVal::Nil).expect("existing temporary root");
        }
        vm.heap.fuel.left = 100;
        let memory = vm.heap.memory;
        serialize_get(&mut vm, b"\x08", &mut 0, None, None, wire::DEPTH).expect("empty table");
        vm.heap.memory - memory
    };
    // The initial temporary-root capacity is four. The table fits in the fourth slot.
    assert_eq!(decode(3), decode(2));
}

#[test]
fn dictionary_charges_for_its_scan_before_allocating_storage() {
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    let result = lua
        .exec(
            "dict",
            b"return {false, false, false, false, false, false, false, false}",
        )
        .expect("dictionary");
    let Value::Table(id) = result[0] else {
        panic!("expected a table");
    };
    let vm = lua.vm();
    vm.heap.fuel.left = 1;
    let memory = vm.heap.memory;
    assert!(matches!(
        prepare_dict(vm, id.0.to_local(), false),
        Err(LuaError::Limit(Limit::FuelPerCall))
    ));
    assert_eq!(vm.heap.memory, memory);

    // Two fuel for the scan (`buffer_dict_header(8)`) plus one per dictionary entry (8).
    vm.heap.fuel.left = 10;
    assert!(
        prepare_dict(vm, id.0.to_local(), false)
            .expect("dictionary fits")
            .is_some()
    );
    assert_eq!(vm.heap.fuel.left, 0);
}
