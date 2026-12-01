//! A small capability table shared by embedding tests and coverage-guided inputs.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use luagee::{Error, Lua, Value};

pub fn install(lua: &mut Lua) -> Result<(), Error> {
    let vm = lua.vm();
    // Installed without running script code; no collection can intervene during construction.
    let table = vm
        .new_table()
        .map_err(|_| Error::Limit(luagee::Limit::Memory))?;
    vm.pin(Value::Table(table))
        .map_err(|_| Error::Limit(luagee::Limit::Memory))?;
    let methods = callbacks();
    for (name, callback) in methods {
        let value = lua.function(name, callback)?;
        let vm = lua.vm();
        let key = vm
            .new_string(name.as_bytes())
            .map_err(|_| Error::Limit(luagee::Limit::Memory))?;
        vm.raw_set(table, key, value)
            .map_err(|_| Error::Limit(luagee::Limit::Memory))?;
    }
    lua.set_global("host", Value::Table(table))?;
    lua.vm()
        .unpin(Value::Table(table))
        .map_err(|_| Error::Limit(luagee::Limit::Memory))?;
    install_foreign_probe(lua, table)?;
    Ok(())
}

fn callbacks() -> Vec<(&'static str, luagee::HostFunction)> {
    let mut methods = argument_callbacks();
    methods.extend(object_callbacks());
    methods.extend(cache_callbacks());
    methods.extend(unrooted_callbacks());
    methods.extend(argument_scope_callbacks());
    methods.extend(raw_table_callbacks());
    methods.extend(counter_callbacks());
    let first = AtomicBool::new(true);
    methods.push((
        "exhaust_once",
        Arc::new(move |vm, _| {
            if first.swap(false, Ordering::Relaxed) {
                vm.charge_fuel(u64::MAX)?;
            }
            vm.results(&[Value::Number(71.0)])
        }),
    ));
    methods
}

fn argument_callbacks() -> Vec<(&'static str, luagee::HostFunction)> {
    vec![
        (
            "arity",
            Arc::new(|vm, args| {
                vm.results(&[
                    Value::Number(args.len() as f64),
                    Value::Boolean(args.is_empty()),
                    vm.arg(args, args.len()),
                ])
            }),
        ),
        (
            "burn",
            Arc::new(|vm, _| {
                vm.charge_fuel(u64::MAX)?;
                Ok(0)
            }),
        ),
        (
            "string",
            Arc::new(|vm, args| {
                let value = vm.check_string(args, 0)?;
                let bytes = vm.bytes(Value::String(value)).unwrap_or_default();
                let size = bytes.len();
                vm.charge_fuel(1 + size as u64 / 16)?;
                let copy = vm.bytes(Value::String(value)).unwrap_or_default().to_vec();
                let string = vm.new_string(&copy)?;
                vm.results(&[string])
            }),
        ),
        (
            "make",
            Arc::new(|vm, args| {
                let value = vm.check_any(args, 0)?;
                let table = vm.new_table()?;
                vm.raw_set(table, Value::Number(1.0), value)?;
                vm.results(&[Value::Table(table)])
            }),
        ),
        (
            "read",
            Arc::new(|vm, args| {
                let table = vm.check_table(args, 0)?;
                let value = vm.raw_get(table, Value::Number(1.0))?;
                vm.results(&[value])
            }),
        ),
        (
            "convert",
            Arc::new(|vm, args| {
                let number = vm.check_integer(args, 0)?;
                vm.opt_integer(args, 1, 7)?;
                let string = vm.check_string(args, 2)?;
                let _bytes = vm.bytes(Value::String(string));
                vm.check_table(args, 3)?;
                vm.results(&[Value::Number(number as f64)])
            }),
        ),
        (
            "optional",
            Arc::new(|vm, args| {
                let number = vm.opt_integer(args, 0, 7)?;
                vm.opt_string(args, 1)?;
                vm.results(&[Value::Number(number as f64)])
            }),
        ),
    ]
}

fn object_callbacks() -> Vec<(&'static str, luagee::HostFunction)> {
    vec![
        (
            "object",
            Arc::new(|vm, args| {
                let number = vm.check_number(args, 0)?;
                let meta = vm.new_table()?;
                let key = vm.new_string(b"__metatable")?;
                let sealed = vm.new_string(b"sealed")?;
                vm.raw_set(meta, key, sealed)?;
                let value = vm.userdata(number, Some(meta), 0)?;
                vm.results(&[value])
            }),
        ),
        (
            "object_value",
            Arc::new(|vm, args| {
                let object = vm.arg(args, 0);
                let number = vm
                    .userdata_ref::<f64>(object)
                    .copied()
                    .ok_or_else(|| vm.arg_error(args, 0, "host object expected"))?;
                vm.results(&[Value::Number(number)])
            }),
        ),
        (
            "bad_key",
            Arc::new(|vm, args| {
                let table = vm.new_table()?;
                vm.raw_set(table, vm.arg(args, 0), Value::Boolean(true))?;
                Ok(0)
            }),
        ),
        (
            "invoke",
            Arc::new(|vm, args| {
                let function = vm.check_any(args, 0)?;
                vm.charge_fuel(1 + args.len() as u64 / 8)?;
                let arguments: Vec<Value> =
                    (1..args.len()).map(|index| vm.arg(args, index)).collect();
                let values = vm.call(function, &arguments)?;
                vm.results(&values)
            }),
        ),
        (
            "collect",
            Arc::new(|vm, args| {
                let function = vm.check_any(args, 0)?;
                let value = vm.check_any(args, 1)?;
                let table = vm.new_table()?;
                vm.pin(Value::Table(table))?;
                vm.raw_set(table, Value::Number(1.0), value)?;
                let result = vm.call(function, &[]);
                vm.unpin(Value::Table(table))?;
                result?;
                vm.results(&[Value::Table(table)])
            }),
        ),
    ]
}

fn cache_callbacks() -> Vec<(&'static str, luagee::HostFunction)> {
    let saved = Arc::new(Mutex::new(Vec::new()));
    vec![
        ("remember", {
            let saved = saved.clone();
            Arc::new(move |vm, args| {
                let value = vm.check_any(args, 0)?;
                vm.pin(value)?;
                saved.lock().unwrap().push(value);
                Ok(0)
            })
        }),
        ("recall", {
            let saved = saved.clone();
            Arc::new(move |vm, _| {
                let value = saved.lock().unwrap().last().copied().unwrap_or(Value::Nil);
                vm.results(&[value])
            })
        }),
        ("forget", {
            let saved = saved.clone();
            Arc::new(move |vm, _| {
                while let Some(value) = saved.lock().unwrap().pop() {
                    vm.unpin(value)?;
                }
                Ok(0)
            })
        }),
        (
            "retain",
            Arc::new(|vm, _| {
                let value = vm.userdata([0u8; 8], None, 4096)?;
                vm.pin(value)?;
                Ok(0)
            }),
        ),
    ]
}

fn unrooted_callbacks() -> Vec<(&'static str, luagee::HostFunction)> {
    let saved = Arc::new(Mutex::new(Value::Nil));
    vec![
        ("save_unrooted", {
            let saved = saved.clone();
            Arc::new(move |vm, args| {
                *saved.lock().unwrap() = vm.check_any(args, 0)?;
                Ok(0)
            })
        }),
        ("read_unrooted", {
            let saved = saved.clone();
            Arc::new(move |vm, _| {
                let val = *saved.lock().unwrap();
                let value = vm.userdata_ref::<f64>(val).copied();
                vm.results(&[value.map_or(Value::Nil, Value::Number)])
            })
        }),
        ("result_unrooted", {
            let saved = saved.clone();
            Arc::new(move |vm, _| {
                let val = *saved.lock().unwrap();
                vm.results(&[val])
            })
        }),
        (
            "error_unrooted",
            Arc::new(move |_, _| {
                let val = *saved.lock().unwrap();
                Err(luagee::LuaError::runtime(
                    val,
                    luagee::Traceback::default(),
                    false,
                ))
            }),
        ),
    ]
}

fn argument_scope_callbacks() -> Vec<(&'static str, luagee::HostFunction)> {
    let saved = Arc::new(Mutex::new(None));
    vec![
        ("save_args", {
            let saved = saved.clone();
            Arc::new(move |_, args| {
                *saved.lock().unwrap() = Some(args);
                Ok(0)
            })
        }),
        (
            "read_args",
            Arc::new(move |vm, _| {
                let args = (*saved.lock().unwrap())
                    .ok_or_else(|| vm.error("no saved callback arguments"))?;
                let value = vm.check_any(args, 0)?;
                vm.results(&[value])
            }),
        ),
        (
            "retain_results",
            Arc::new(|vm, args| {
                let values = vm.call(vm.arg(args, 0), &[])?;
                vm.call(vm.arg(args, 1), &[])?;
                vm.results(&values)
            }),
        ),
    ]
}

fn raw_table_callbacks() -> Vec<(&'static str, luagee::HostFunction)> {
    vec![
        (
            "raw_get",
            Arc::new(|vm, args| {
                let table = vm.check_table(args, 0)?;
                let key = vm.check_any(args, 1)?;
                let value = vm.raw_get(table, key)?;
                vm.results(&[value])
            }),
        ),
        (
            "raw_set",
            Arc::new(|vm, args| {
                let table = vm.check_table(args, 0)?;
                let key = vm.check_any(args, 1)?;
                let value = vm.check_any(args, 2)?;
                vm.raw_set(table, key, value)?;
                vm.results(&[Value::Table(table)])
            }),
        ),
        (
            "set_metatable",
            Arc::new(|vm, args| {
                let table = vm.check_table(args, 0)?;
                let metatable = match vm.arg(args, 1) {
                    Value::Nil => None,
                    Value::Table(table) => Some(table),
                    _ => return Err(vm.arg_error(args, 1, "table or nil expected")),
                };
                vm.set_metatable(table, metatable)?;
                vm.results(&[Value::Table(table)])
            }),
        ),
    ]
}

struct Counter(u64);

fn counter_callbacks() -> Vec<(&'static str, luagee::HostFunction)> {
    vec![
        (
            "counter",
            Arc::new(|vm, args| {
                let number = vm.check_integer(args, 0)?.unsigned_abs();
                let value = vm.userdata(Counter(number), None, 0)?;
                vm.results(&[value])
            }),
        ),
        (
            "counter_value",
            Arc::new(|vm, args| {
                let value = vm.arg(args, 0);
                let Some(counter) = vm.userdata_ref::<Counter>(value) else {
                    return Err(vm.arg_error(args, 0, "counter expected"));
                };
                let number = counter.0;
                vm.results(&[Value::Number(number as f64)])
            }),
        ),
        (
            "increment",
            Arc::new(|vm, args| {
                let value = vm.arg(args, 0);
                let Some(counter) = vm.userdata_mut::<Counter>(value) else {
                    return Err(vm.arg_error(args, 0, "counter expected"));
                };
                counter.0 = counter.0.saturating_add(1);
                let number = counter.0;
                vm.results(&[Value::Number(number as f64)])
            }),
        ),
        ("bad_count", Arc::new(|_, _| Ok(1))),
    ]
}

fn install_foreign_probe(lua: &mut Lua, table: luagee::TableId) -> Result<(), Error> {
    let own = lua.vm().userdata(29f64, None, 0).map_err(setup_error)?;
    lua.pin(own)?;
    let mut other = Lua::new(
        luagee::Limits::DEFAULT,
        luagee::Keys {
            hash: [1, 2],
            random: 3,
        },
    )?;
    let foreign = other.vm().userdata(17f64, None, 0).map_err(setup_error)?;
    other.pin(foreign)?;
    let foreign_table = other.vm().new_table().map_err(setup_error)?;
    other.pin(Value::Table(foreign_table))?;
    let foreign_string = other.string(b"foreign bytes")?;
    other.pin(foreign_string)?;
    let saved = Arc::new(Mutex::new(None));
    let capture = saved.clone();
    let function = other.function(
        "capture",
        Arc::new(move |_, args| {
            *capture.lock().unwrap() = Some(args);
            Ok(0)
        }),
    )?;
    other.set_global("capture", function)?;
    other.exec("capture", b"return capture(17)")?;
    let other = Mutex::new(other);
    let probe = lua.function(
        "foreign_probe",
        Arc::new(move |vm, _| {
            let _keep_alive = &other;
            assert!(vm.userdata_ref::<f64>(foreign).is_none());
            assert!(vm.userdata_mut::<f64>(foreign).is_none());
            assert!(vm.bytes(foreign_string).is_none());
            assert!(vm.pin(foreign).is_err());
            assert!(vm.raw_get(foreign_table, Value::Number(1.0)).is_err());
            assert!(
                vm.check_any(
                    (*saved.lock().unwrap()).expect("captured foreign context"),
                    0
                )
                .is_err()
            );
            vm.results(&[Value::Boolean(true)])
        }),
    )?;
    let key = lua.string(b"foreign_probe")?;
    lua.vm().raw_set(table, key, probe).map_err(setup_error)
}

fn setup_error(error: luagee::LuaError) -> Error {
    match error {
        luagee::LuaError::Limit(limit) => Error::Limit(limit),
        other => Error::Runtime {
            message: format!("fixture setup failed: {other:?}"),
            traceback: Vec::new(),
        },
    }
}
