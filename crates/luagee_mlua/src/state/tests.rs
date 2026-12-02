use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use crate::{Error, Function, GcStress, Limit, Limits, Lua, ModuleName, Result};

const WATCHDOG: Duration = Duration::from_secs(10);
const STRESS_MODES: [GcStress; 3] = [GcStress::Off, GcStress::Incremental, GcStress::Full];

#[derive(Debug, PartialEq)]
enum Event {
    Waiting,
    Completed,
}

fn wait_inside_vm() -> (
    impl Fn() + Send + Sync + 'static,
    mpsc::Receiver<()>,
    mpsc::Sender<()>,
) {
    let (entered, inside_vm) = mpsc::channel();
    let (leave, released) = mpsc::channel();
    let released = Mutex::new(released);
    let pause = move || {
        entered.send(()).unwrap();
        released.lock().unwrap().recv_timeout(WATCHDOG).unwrap();
    };
    (pause, inside_vm, leave)
}

fn contend<A: Send, B: Send>(
    lua: &Lua,
    inside_vm: mpsc::Receiver<()>,
    leave: mpsc::Sender<()>,
    owner: impl FnOnce() -> A + Send,
    waiter: impl FnOnce() -> B + Send,
) -> (A, B) {
    let (send_event, event) = mpsc::channel();
    let on_wait = send_event.clone();
    *lua.inner().wait_observer.lock().unwrap() =
        Some(Box::new(move || on_wait.send(Event::Waiting).unwrap()));

    thread::scope(|scope| {
        let owner = scope.spawn(owner);
        inside_vm.recv_timeout(WATCHDOG).unwrap();
        let waiter = scope.spawn(move || {
            let result = waiter();
            send_event.send(Event::Completed).unwrap();
            result
        });
        let first_event = event.recv_timeout(WATCHDOG);
        leave.send(()).unwrap();
        let owner_result = owner.join().unwrap();
        let waiter_result = waiter.join().unwrap();
        assert_eq!(first_event.unwrap(), Event::Waiting);
        (owner_result, waiter_result)
    })
}

#[test]
fn foreign_thread_waits_through_nested_callbacks_and_lua_frames() -> Result<()> {
    for stress in STRESS_MODES {
        for _ in 0..8 {
            let lua = Lua::new();
            lua.set_gc_stress(stress);
            let (pause, inside_vm, leave) = wait_inside_vm();
            let inner = lua.create_function(move |lua, ()| {
                pause();
                lua.load("return 21").eval::<i64>()
            })?;
            let outer = lua.create_function(move |_, ()| inner.call::<i64>(()))?;
            lua.globals().set("outer", outer)?;
            let owner = lua
                .load("local n = outer(); owner_finished = n; return n * 2")
                .into_function()?;
            let waiter = lua.load("return owner_finished").into_function()?;
            let (owner, waiter) = contend(
                &lua,
                inside_vm,
                leave,
                || owner.call::<i64>(()),
                || waiter.call::<i64>(()),
            );
            assert_eq!(owner?, 42);
            assert_eq!(waiter?, 21);
        }
    }
    Ok(())
}

#[test]
fn callback_panic_wakes_waiting_thread_and_preserves_retirement() -> Result<()> {
    for stress in STRESS_MODES {
        for _ in 0..8 {
            let lua = Lua::new();
            lua.set_gc_stress(stress);
            let (pause, inside_vm, leave) = wait_inside_vm();
            let panic = lua.create_function(move |_, ()| -> Result<()> {
                pause();
                panic!("nested callback panicked");
            })?;
            let nested = lua.load("return function(f) f() end").eval::<Function>()?;
            let outer = lua.create_function(move |_, ()| nested.call::<()>(panic.clone()))?;
            let (owner, waiter) = contend(
                &lua,
                inside_vm,
                leave,
                || catch_unwind(AssertUnwindSafe(|| outer.call::<()>(()))),
                || lua.load("return 42").into_function(),
            );
            assert!(owner.is_err());
            assert!(matches!(waiter, Err(Error::RuntimeError(msg)) if msg.contains("retired")));
        }
    }
    Ok(())
}

fn during_print<T: Send>(lua: &Lua, waiter: impl FnOnce() -> T + Send) -> Result<T> {
    let (pause, inside_vm, leave) = wait_inside_vm();
    lua.set_print(Box::new(move |_| pause()));
    let owner = lua.load("print('pause')").into_function()?;
    let (owner, waiter) = contend(lua, inside_vm, leave, || owner.call::<()>(()), waiter);
    owner?;
    Ok(waiter)
}

#[test]
fn busy_vm_inspection_waits_for_real_limits_and_memory() -> Result<()> {
    let limits = Limits::DEFAULT.with_memory(4 << 20);
    let lua = Lua::new_with_limits(limits)?;
    let memory = during_print(&lua, || lua.used_memory())?;
    assert_eq!(memory, lua.used_memory());
    assert!(memory > 0);
    assert_eq!(during_print(&lua, || lua.limits())?.memory, limits.memory);
    Ok(())
}

#[test]
fn busy_vm_tick_refill_waits_and_applies() -> Result<()> {
    let limits = Limits::DEFAULT.with_fuel_per_tick(100_000);
    let lua = Lua::new_with_limits(limits)?;
    during_print(&lua, || lua.begin_tick())?;
    assert_eq!(lua.tick_fuel_left(), limits.fuel_per_tick);
    Ok(())
}

#[test]
fn busy_vm_loader_and_print_updates_wait_and_apply() -> Result<()> {
    let lua = Lua::new();
    during_print(&lua, || {
        lua.set_loader(|_: &ModuleName| Some(b"return 42".to_vec()));
    })?;
    assert_eq!(lua.load("return require('answer')").eval::<i64>()?, 42);
    let output = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&output);
    during_print(&lua, || {
        lua.set_print(Box::new(move |bytes| {
            captured.lock().unwrap().extend_from_slice(bytes);
        }));
    })?;
    lua.load("print('updated')").exec()?;
    assert_eq!(*output.lock().unwrap(), b"updated\n");
    Ok(())
}

#[test]
fn reflection_reports_memory_limit_when_pinning_fails() -> Result<()> {
    let lua = Lua::new();
    let table = lua.create_table()?;
    table.set_metatable(Some(lua.create_table()?))?;
    let function = lua
        .load("")
        .set_environment(lua.create_table()?)
        .into_function()?;
    let userdata = lua.create_any_userdata(42)?;
    let _pad = lua.create_string(vec![b'p'; Limits::MIN_MEMORY])?;

    let inner = lua.inner();
    inner.with_lua(|raw| Ok(raw.set_limits(Limits::DEFAULT.with_memory(Limits::MIN_MEMORY))?))?;
    // Force the next handle to use a sparse key, so its insertion must grow the registry.
    let mut slots = inner.slots.lock().unwrap();
    slots.next = 1 << 26;
    slots.free.clear();
    drop(slots);
    for (operation, result) in [
        ("table metatable", table.metatable()),
        ("function environment", function.environment()),
        ("userdata metatable", userdata.metatable()),
    ] {
        assert!(
            matches!(result, Err(Error::Limit(Limit::Memory))),
            "{operation}: {result:?}"
        );
    }
    Ok(())
}
