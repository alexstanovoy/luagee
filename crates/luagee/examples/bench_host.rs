//! Runs the shared Rust boundary kernels against the low-level host API.

#![forbid(unsafe_code)]
#![allow(clippy::float_arithmetic)] // The shared kernels use Lua numbers for both API paths.

use std::sync::Arc;

use luagee::{Keys, Limits, Lua, Value};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os().nth(1).expect("usage: bench_host FILE");
    let source = std::fs::read(path)?;
    let limits = Limits::DEFAULT
        .with_fuel_per_call(1 << 40)
        .with_fuel_per_tick(1 << 40);
    let mut lua = Lua::new(
        limits,
        Keys {
            hash: [0, 0],
            random: 0,
        },
    )?;

    let step = lua.function(
        "host_step",
        Arc::new(|vm, args| {
            let n = vm.check_number(args, 0)?;
            vm.results(&[Value::Number(n + 3.0)])
        }),
    )?;
    lua.set_global("host_step", step)?;

    let methods = lua.new_table()?;
    let meta = lua.new_table()?;
    let method = lua.function(
        "step",
        Arc::new(|vm, args| {
            let object = vm.arg(args, 0);
            let state = vm.check_table(args, 1)?;
            let n = vm.check_number(args, 2)?;
            let Value::Number(old) = vm.raw_get_field(state, b"value")? else {
                panic!("expected numeric table field");
            };
            let data = vm.userdata_mut::<f64>(object).expect("counter userdata");
            *data = (*data + n) % 8191.0;
            let next = (old + *data) % 8191.0;
            vm.raw_set_field(state, b"value", Value::Number(next))?;
            vm.results(&[Value::Number(next)])
        }),
    )?;
    lua.vm()
        .raw_set_field(methods, b"step", method)
        .expect("set method");
    lua.vm()
        .raw_set_field(meta, b"__index", Value::Table(methods))
        .expect("set __index");
    let object = lua.userdata_typed(7.0_f64, Some(meta), 0)?;
    lua.set_global("host_object", object)?;

    let before = lua.tick_fuel_left();
    let values = lua.exec("bench_host", &source)?;
    let [Value::Number(checksum)] = values.as_slice() else {
        panic!("expected one numeric checksum");
    };
    println!("{checksum}");
    eprintln!("fuel={}", before - lua.tick_fuel_left());
    Ok(())
}
