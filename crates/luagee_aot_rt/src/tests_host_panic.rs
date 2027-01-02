use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use super::{GcStress, Keys, Limits, Lua, Program, Value};
use crate::rt;

/// Verifies that automatic GC cycles (which check `finalizing == 0`, unlike `Lua::collect`) keep
/// finalizing queued and newly dead userdata after a host panic inside `__gc` is caught either at
/// the top level or inside an intermediate host callback.
fn assert_automatic_finalizers_recover(program: &'static Program, catch_in_callback: bool) {
    let keys = Keys {
        hash: [41, 43],
        random: 47,
    };
    let mut lua = Lua::open(program, Limits::DEFAULT, keys);

    let ran: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let ran_cb = Arc::clone(&ran);
    let gc = lua
        .function(
            "panicking_gc",
            Arc::new(move |vm, args| {
                let ud = vm.arg(args, 0);
                let id = *vm.userdata_ref::<u8>(ud).expect("u8 userdata");
                assert!(id != 1, "intentional panic inside __gc finalizer");
                ran_cb.lock().expect("ran").push(id);
                Ok(0)
            }),
        )
        .expect("panicking_gc");

    let mt = lua.gives(|vm| vm.new_table()).expect("mt");
    lua.gives(|vm| vm.raw_set_field(mt, b"__gc", gc))
        .expect("set __gc");
    lua.pin(Value::Table(mt)).expect("pin mt");

    let bridge = lua
        .function(
            "bridge",
            Arc::new(|vm, args| {
                let f = vm.arg(args, 0);
                let caught = catch_unwind(AssertUnwindSafe(|| vm.call(f, &[])));
                assert!(caught.is_err(), "finalizer panic must unwind into callback");
                Ok(0)
            }),
        )
        .expect("bridge");
    lua.pin(bridge).expect("pin bridge");

    let noop = lua.function("noop", Arc::new(|_, _| Ok(0))).expect("noop");
    lua.pin(noop).expect("pin noop");

    let collect = lua.global("collectgarbage").expect("collectgarbage");
    assert!(!matches!(collect, Value::Nil), "collectgarbage global");

    // Finalizers run in LIFO creation order: `1` panics first, leaving `2` queued.
    let _u2 = lua.gives(|vm| vm.userdata(2u8, Some(mt), 0)).expect("u2");
    let _u1 = lua.gives(|vm| vm.userdata(1u8, Some(mt), 0)).expect("u1");

    if catch_in_callback {
        lua.call(bridge, &[collect])
            .expect("intermediate callback catches panic and completes normally");
    } else {
        let caught = catch_unwind(AssertUnwindSafe(|| lua.call(collect, &[])));
        assert!(caught.is_err(), "finalizer panic must unwind to embedder");
    }
    assert_eq!(lua.vm.x.hosting, 0);

    // Create newly dead userdata `3` and drive automatic GC (NOT `Lua::collect`).
    let _u3 = lua.gives(|vm| vm.userdata(3u8, Some(mt), 0)).expect("u3");
    lua.set_gc_stress(GcStress::Full);
    for _ in 0..8 {
        lua.gives(|vm| vm.new_table()).expect("garbage");
        lua.call(noop, &[]).expect("noop");
    }

    assert_eq!(
        *ran.lock().expect("ran"),
        vec![2, 3],
        "automatic GC must finalize queued and newly dead userdata after caught panic"
    );
}

#[test]
fn finalizers_keep_running_after_top_level_caught_panic() {
    static UNCOUNTED: Program = rt::empty_program(false);
    assert_automatic_finalizers_recover(&UNCOUNTED, false);
}

#[test]
fn finalizers_keep_running_after_intermediate_callback_caught_panic() {
    static UNCOUNTED: Program = rt::empty_program(false);
    assert_automatic_finalizers_recover(&UNCOUNTED, true);
}

#[cfg(feature = "fuel")]
#[test]
fn finalizers_keep_running_after_top_level_caught_panic_counted() {
    static COUNTED: Program = rt::empty_program(true);
    assert_automatic_finalizers_recover(&COUNTED, false);
}

#[cfg(feature = "fuel")]
#[test]
fn finalizers_keep_running_after_intermediate_callback_caught_panic_counted() {
    static COUNTED: Program = rt::empty_program(true);
    assert_automatic_finalizers_recover(&COUNTED, true);
}

#[cfg(feature = "fuel")]
#[test]
fn opaque_userdata_extra_bytes_do_not_inflate_aot_collection_fuel_price() {
    static COUNTED: Program = rt::empty_program(true);
    let keys = Keys {
        hash: [41, 43],
        random: 47,
    };
    let measure = |extra_bytes: usize| -> (usize, u64) {
        let mut lua = Lua::open(&COUNTED, Limits::DEFAULT, keys);
        if extra_bytes > 0 {
            let ud = lua
                .gives(|vm| vm.userdata(0u8, None, extra_bytes))
                .expect("host userdata");
            lua.pin(ud).expect("pin");
        }
        lua.collect().expect("initial collect");
        let mem = lua.memory();
        let collect = lua.global("collectgarbage").expect("collectgarbage");
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        lua.call(collect, &[]).expect("collectgarbage");
        let spent = before - lua.tick_fuel_left();
        (mem, spent)
    };
    let (base_mem, base_gc) = measure(0);
    let (big_mem, big_gc) = measure(16 << 20);
    assert!(
        big_mem >= base_mem + (16 << 20),
        "opaque host storage must still count toward Limits::memory: base={base_mem} big={big_mem}"
    );
    assert!(
        big_gc <= base_gc + 8,
        "16 MiB opaque host userdata must not add bytes/256 to AOT collectgarbage fuel: base={base_gc} big={big_gc}"
    );

    // Also check string.buffer growth, free, and GC sweep synchronization.
    let mut lua = Lua::open(
        &COUNTED,
        Limits::DEFAULT
            .with_fuel_per_call(2_000_000)
            .with_fuel_per_tick(4_000_000),
        keys,
    );
    let collect = lua.global("collectgarbage").expect("collectgarbage");
    let require = lua.global("require").expect("require");
    let mod_name = lua.string(b"string.buffer").expect("mod name");
    lua.begin_tick();
    let Value::Table(buf_mod) = lua.call(require, &[mod_name]).expect("require")[0] else {
        panic!("string.buffer module table");
    };
    let new_fn = lua
        .gives(|vm| vm.raw_get_field(buf_mod, b"new"))
        .expect("new");
    let buf = lua
        .call(new_fn, &[Value::Number((1 << 20) as f64)])
        .expect("buffer.new")[0];
    lua.set_global("b", buf).expect("keep buffer");
    let buf_mt = super::TableId(rt::lib::BUFFER_META);
    let put_fn = lua
        .gives(|vm| vm.raw_get_field(buf_mt, b"put"))
        .expect("put");
    let payload = lua.string(&vec![b'a'; 1 << 20]).expect("payload");
    lua.begin_tick();
    lua.call(put_fn, &[buf, payload]).expect("buffer:put");
    lua.collect().expect("collect with buffer");
    assert!(lua.memory() >= (1 << 20));
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    lua.call(collect, &[]).expect("gc with buffer");
    let spent = before - lua.tick_fuel_left();
    assert!(
        spent < 1_000,
        "1 MiB string.buffer must not add 4096 fuel to AOT collectgarbage: spent={spent}"
    );
    let free_fn = lua
        .gives(|vm| vm.raw_get_field(buf_mt, b"free"))
        .expect("free");
    lua.begin_tick();
    lua.call(free_fn, &[buf]).expect("buffer:free");
    lua.set_global("b", Value::Nil).expect("drop buffer");
    lua.collect().expect("collect after drop");
    assert_eq!(
        lua.vm.x.opaque_userdata_bytes, 0,
        "opaque_userdata_bytes must return to 0 after freeing and sweeping buffer"
    );
}
