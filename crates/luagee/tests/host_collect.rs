//! A host that builds a large heap before it runs a script can collect it first, so that the script's first metered call
//! does not pay for tracing what the host built (the collector's threshold starts at a megabyte).

use luagee::{Keys, Limits, Lua};

const KEYS: Keys = Keys {
    hash: [17, 19],
    random: 23,
};

/// A script that allocates a little and does a little work; small enough never to start a collection by itself.
/// Ample fuel: the host's setup must not be the thing that runs out.
const LIMITS: Limits = Limits::DEFAULT
    .with_fuel_per_call(1 << 40)
    .with_fuel_per_tick(1 << 40);

const SCRIPT: &[u8] = b"local t = {} for i = 1, 20 do t[i] = {i} end return #t";

/// The fuel the script's first call spends after the host installed `entries` globals, collecting before it when asked.
fn first_call_fuel(entries: u32, collect: bool) -> u64 {
    let mut lua = Lua::new(LIMITS, KEYS).unwrap();
    // Host calls run no instruction, so the collector never gets a point to start at: the heap grows past its
    // threshold unobserved, as it does while a host installs a large API.
    for index in 0..entries {
        let table = lua.vm().new_table().unwrap();
        lua.set_global(&format!("Name{index}"), luagee::Value::Table(table))
            .unwrap();
    }
    if collect {
        lua.collect().unwrap();
    }
    let script = lua.load("script", SCRIPT).unwrap();
    lua.begin_tick();
    lua.call(script, &[]).unwrap();
    LIMITS.fuel_per_tick - lua.tick_fuel_left()
}

#[test]
fn the_first_call_pays_for_a_heap_the_host_built_when_the_host_does_not_collect() {
    // Under zero-fuel automatic GC, host heap setup never leaks into script fuel even without `lua.collect()`.
    assert_eq!(first_call_fuel(40_000, false), first_call_fuel(0, false));
}

#[test]
fn collecting_after_host_setup_makes_the_first_call_cost_what_it_costs_on_an_empty_heap() {
    assert_eq!(first_call_fuel(40_000, true), first_call_fuel(0, true));
}

#[test]
fn the_cost_of_the_first_call_after_a_host_collection_does_not_grow_with_the_heap() {
    assert_eq!(first_call_fuel(10_000, true), first_call_fuel(40_000, true));
}

#[test]
fn the_cost_of_the_first_call_after_a_host_collection_is_the_same_on_every_run() {
    assert_eq!(first_call_fuel(40_000, true), first_call_fuel(40_000, true));
}
