//! Runs the shared Rust boundary kernels against the Send mlua facade.

#![forbid(unsafe_code)]
#![allow(clippy::float_arithmetic)] // The shared kernels use Lua numbers for both API paths.

use luagee_mlua::{Keys, Limits, Lua, Table, UserData, UserDataMethods};

struct Counter(f64);

impl UserData for Counter {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method_mut("step", |_, this, (state, n): (Table, f64)| {
            let old: f64 = state.raw_get("value")?;
            this.0 = (this.0 + n) % 8191.0;
            let next = (old + this.0) % 8191.0;
            state.raw_set("value", next)?;
            Ok(next)
        });
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    fn require_send<T: Send>(_: &T) {}
    let path = std::env::args_os().nth(1).expect("usage: bench_mlua FILE");
    let source = std::fs::read(path)?;
    let limits = Limits::DEFAULT
        .with_fuel_per_call(1 << 40)
        .with_fuel_per_tick(1 << 40);
    let lua = Lua::new_with_limits_and_keys(
        limits,
        Keys {
            hash: [0, 0],
            random: 0,
        },
    )?;
    require_send(&lua);
    let globals = lua.globals();
    globals.set("host_step", lua.create_function(|_, n: f64| Ok(n + 3.0))?)?;
    globals.set("host_object", lua.create_userdata(Counter(7.0))?)?;

    let before = lua.tick_fuel_left();
    let checksum: f64 = lua.load(source).set_name("bench_mlua").eval()?;
    println!("{checksum}");
    eprintln!("fuel={}", before - lua.tick_fuel_left());
    Ok(())
}
