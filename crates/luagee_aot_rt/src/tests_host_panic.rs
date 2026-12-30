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
