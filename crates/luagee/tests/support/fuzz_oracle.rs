//! Shared fuzz survival oracle used by `tests/support/corpus.rs` and `fuzz/src/lib.rs`.

use luagee::{Error, Limit, Limits, Lua};

/// Small limits, so each input ends fast: those the fuzz targets run their inputs under.
pub const FUZZ_LIMITS: Limits = Limits::DEFAULT
    .with_fuel_per_call(200_000)
    .with_fuel_per_tick(400_000)
    .with_memory(8 << 20)
    .with_string_length(1 << 20)
    .with_call_depth(400)
    .with_syntax_depth(100)
    .with_pattern_depth(100)
    .with_function_upvalues(60)
    .with_module_size(1 << 16)
    .with_scripts_size(1 << 18)
    .with_module_count(32);

/// Runs `run_input` on `lua`, then checks what the sandbox promises: memory counted stays under the ceiling,
/// the interpreter still runs a probe function within a few ticks (or hits `Limit::Memory` if the input filled
/// the cap), and `collect` leaves at most `FUZZ_LIMITS.memory`.
pub fn survives_with(
    lua: &mut Lua,
    run_input: impl FnOnce(&mut Lua) -> Result<(), String>,
) -> Result<(), String> {
    // Loaded first: the input may use up the source limits, which last the interpreter's life.
    let after = lua
        .load(
            "after",
            b"local t = {} for i = 1, 10 do t[i] = i end return #t",
        )
        .map_err(|e| format!("the probe does not compile: {e}"))?;
    lua.pin(after).expect("root fits");
    run_input(lua)?;
    let ceiling = FUZZ_LIMITS.memory + FUZZ_LIMITS.memory / 4;
    if lua.memory() > ceiling {
        return Err(format!(
            "counted {} bytes, past the ceiling {ceiling}",
            lua.memory()
        ));
    }
    let mut ran = Err(Error::Limit(Limit::FuelPerCall));
    for _ in 0..10 {
        lua.begin_tick();
        ran = lua.call(after, &[]);
        if !matches!(
            ran,
            Err(Error::Limit(Limit::FuelPerCall | Limit::FuelPerTick))
        ) {
            break;
        }
    }
    match ran {
        Ok(values) if values.len() == 1 => {}
        Err(Error::Limit(Limit::Memory)) => {}
        other => return Err(format!("the interpreter broke: {other:?}")),
    }
    match lua.collect() {
        Ok(()) if lua.memory() > FUZZ_LIMITS.memory => {
            Err(format!("a collection left {} bytes", lua.memory()))
        }
        Ok(()) | Err(Error::Limit(Limit::Memory)) => Ok(()),
        Err(error) => Err(format!("a collection failed: {error:?}")),
    }
}
