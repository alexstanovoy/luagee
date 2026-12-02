//! Host-boundary call fuel formulas and documented ordinary-code load prices.
//! Per-operation asymptotic fuel contracts are verified parametrically in `src/work/tests.rs`.

use std::sync::Arc;

use luagee::{Keys, Limits, Lua, Value};

/// The fuel a chunk costs, found by running it with ample fuel.
fn price(source: &str) -> u64 {
    let budget = 1 << 40;
    let mut lua = interpreter(budget);
    lua.exec("priced", source.as_bytes())
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    budget - lua.tick_fuel_left()
}

fn interpreter(fuel: u64) -> Lua {
    Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(fuel)
            .with_fuel_per_tick(fuel),
        Keys {
            hash: [193, 271],
            random: 0,
        },
    )
    .expect("state")
}

/// A host function that does nothing, and a Lua function that does nothing, as `Value`s of `lua`.
fn empty_functions(lua: &mut Lua) -> (Value, Value) {
    let native = lua
        .function("nothing", Arc::new(|vm, _args| vm.results(&[])))
        .expect("a host function");
    let script = lua
        .exec("empty", b"return function() end")
        .expect("a function")[0];
    (native, script)
}

fn arguments(count: usize) -> Vec<Value> {
    vec![Value::Number(1.0); count]
}

/// The fuel a top-level `Lua::call` of `function` with `count` arguments spends.
fn host_call_price(lua: &mut Lua, function: Value, count: usize) -> u64 {
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    lua.call(function, &arguments(count)).expect("the call");
    before - lua.tick_fuel_left()
}

/// The fuel a `Vm::call` of `function` with `count` arguments spends inside a host function (the outer call's own
/// price taken off).
fn callback_call_price(lua: &mut Lua, function: Value, count: usize) -> u64 {
    let caller = lua
        .function(
            "caller",
            Arc::new(move |vm, _args| {
                vm.call(function, &arguments(count))?;
                vm.results(&[])
            }),
        )
        .expect("a host function");
    let (idle, _) = empty_functions(lua);
    host_call_price(lua, caller, 0) - host_call_price(lua, idle, 0)
}

#[test]
fn a_host_call_pays_for_its_arguments_and_one_more_for_the_call_of_a_native_or_the_return_of_a_lua_function()
 {
    let mut lua = interpreter(1 << 20);
    let (native, script) = empty_functions(&mut lua);
    // `Lua::call`: `1 + arguments / 8` to cross the boundary, then the callee. A Lua callee runs instructions (an
    // empty one, its return: 1); a native has none, so the call itself costs 1, as a native called by a native does.
    // So a call is never free and an empty native costs what an empty Lua function does.
    for (count, crossing) in [(0, 1), (7, 1), (8, 2), (16, 3)] {
        assert_eq!(
            host_call_price(&mut lua, native, count),
            crossing + 1,
            "a native, {count} arguments"
        );
        assert_eq!(
            host_call_price(&mut lua, script, count),
            crossing + 1,
            "an empty Lua function, {count} arguments"
        );
    }
}

#[test]
fn a_call_from_a_host_callback_pays_both_boundary_crossings_and_one_for_the_call_of_a_native_or_a_return()
 {
    let mut lua = interpreter(1 << 20);
    let (native, script) = empty_functions(&mut lua);
    // `Vm::call`: `1 + arguments / 8` in, `1 + results / 8` out, and the callee as above.
    for (count, crossing) in [(0, 1), (8, 2), (16, 3)] {
        assert_eq!(
            callback_call_price(&mut lua, native, count),
            crossing + 1 + 1,
            "a native, {count} arguments"
        );
        assert_eq!(
            callback_call_price(&mut lua, script, count),
            crossing + 1 + 1,
            "an empty Lua function, {count} arguments"
        );
    }
}

#[test]
fn resumable_builtins_charge_host_calls_and_return_every_result_to_the_callback() {
    let mut lua = interpreter(1 << 20);
    let functions = lua
        .exec(
            "read_protected_call",
            b"return tostring, pcall, function(value) return value, nil, value + 1 end",
        )
        .unwrap();
    let [tostring, pcall, body] = functions.as_slice() else {
        panic!("expected three functions");
    };
    let (tostring, pcall, body) = (*tostring, *pcall, *body);
    let text = lua.string(b"already a string").unwrap();
    let nested = lua
        .function(
            "nested",
            Arc::new(move |vm, _| {
                let before = vm.fuel_left();
                assert_eq!(vm.call(tostring, &[text])?, [text]);
                // 1 fuel entering, 1 for the native call, 1 returning.
                assert_eq!(before - vm.fuel_left(), 3);
                let results = vm.call(pcall, &[body, Value::Number(7.0)])?;
                vm.results(&results)
            }),
        )
        .unwrap();
    assert_eq!(
        lua.call(nested, &[]).unwrap(),
        [
            Value::Boolean(true),
            Value::Number(7.0),
            Value::Nil,
            Value::Number(8.0)
        ]
    );
}

#[test]
fn default_sort_fuel_counts_comparisons_and_writes_at_partition_edges() {
    let mut lua = interpreter(1 << 20);
    for (source, fuel) in [
        ("return table.sort, {1, 2, 3, 4}", 13),
        ("return table.sort, {4, 4, 4, 4}", 16),
        (
            "return table.sort, {'alphabetabcdefgh', 'alphabetabcdefgh'}",
            4,
        ),
    ] {
        let inputs = lua.exec("sort_inputs", source.as_bytes()).unwrap();
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        assert!(lua.call(inputs[0], &inputs[1..]).unwrap().is_empty());
        // Host entry and native call, one per comparison, and one per write.
        // The string comparison also pays for its sixteen bytes.
        assert_eq!(before - lua.tick_fuel_left(), fuel, "{source}");
    }
}

/// A block of ordinary code, about 280 bytes: `docs/embedding.md` quotes what loading it repeated costs.
const ORDINARY: &str = "do
  local function clamp(value, low, high)
    if value < low then return low end
    if value > high then return high end
    return value
  end
  local items = { 'alpha', 'beta', 'gamma' }
  local counts = {}
  for index, name in ipairs(items) do
    counts[name] = clamp(index * 3, 1, 5) -- keep it small
  end
end
";

/// What `load` of `ORDINARY` repeated costs by itself: the price of the chunk that builds the source and loads it,
/// less the price of the chunk that only builds it. Besides the bytes it loads.
fn ordinary_load_price(repeats: usize) -> (usize, u64) {
    let building =
        format!("local block = [==[{ORDINARY}]==] local s = string.rep(block, {repeats})");
    let loading = format!("{building} assert(load(s))");
    (ORDINARY.len() * repeats, price(&loading) - price(&building))
}

#[test]
fn loading_ordinary_code_costs_the_prices_the_readme_gives() {
    // (repeats, bytes, fuel). Before tokens were paid for, `load` cost a quarter fuel a byte: 319 and 28,710.
    let pinned = [(4, 1276, 2636), (360, 114_840, 236_083)];
    let mut wrong = Vec::new();
    for (repeats, bytes, recorded) in pinned {
        let (loaded, fuel) = ordinary_load_price(repeats);
        eprintln!(
            "{repeats}: {loaded} bytes, before {}, after {fuel}",
            loaded / 4
        );
        if (loaded, fuel) != (bytes, recorded) {
            wrong.push(format!(
                "{repeats} repeats: {loaded} bytes, {fuel} fuel; recorded {bytes}, {recorded}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The fixtures prepare a single call. A limit is checked at the same boundary as an ordinary Lua callback.
fn check_precharge(source: &str, fuel: u64) {
    use luagee::{Error, Limit};
    for hash in [[0, 0], [1, 2], [u64::MAX; 2]] {
        for (budget, refused) in [(fuel, true), (250_000, false)] {
            let mut lua = Lua::new(
                Limits::DEFAULT
                    .with_fuel_per_call(budget)
                    .with_fuel_per_tick(budget),
                Keys { hash, random: 0 },
            )
            .expect("state");
            let function = lua.load("priced", source.as_bytes()).expect("a fixture");
            let result = lua.call(function, &[]);
            if refused {
                assert!(
                    matches!(result, Err(Error::Limit(Limit::FuelPerCall))),
                    "expected a fuel limit at {budget} for {source}: {result:?}"
                );
                assert_eq!(lua.tick_fuel_left(), 0);
            } else {
                let values = result.unwrap_or_else(|error| panic!("{source}: {error}"));
                if source.starts_with("return pcall(") {
                    assert_eq!(values.first(), Some(&Value::Boolean(true)), "{source}");
                    assert!(lua.bytes(values[1]).is_some(), "{source}");
                }
            }
        }
    }
}

#[test]
fn high_precision_decimal_conversions_require_fuel_before_rendering() {
    for (conversion, value) in [
        ("%.99g", "1e300"),
        ("%.99e", "4.9e-324"),
        ("%99.99F", "1e300"),
        ("%99.99G", "4.9e-324"),
    ] {
        check_precharge(
            &format!("return pcall(string.format, '{conversion}', {value})"),
            96,
        );
    }
}

#[test]
fn implicit_decimal_formatting_and_remainder_prepay_exponent_work() {
    check_precharge("return tostring(1e300)", 64);
    check_precharge("return '' .. 1e300", 64);
    check_precharge("return math.fmod(1e300, 1e-300)", 64);
}

#[test]
fn rendering_padding_escaping_and_traceback_frames_are_prepaid() {
    for conversion in ["%99.99d", "%99.99x", "%99.99a"] {
        check_precharge(&format!("return string.format('{conversion}', 1)"), 30);
    }
    check_precharge("return bit.tohex(1, 254)", 40);
    let text = "x".repeat(256);
    check_precharge(&format!("return string.format('%q', '{text}')"), 64);
    check_precharge(&format!("return string.gsub('a', 'a', '{text}')"), 64);
    check_precharge(
        "local function f() return debug.traceback() end; local t = f(); return t",
        10,
    );
}

#[test]
fn hash_capacity_reservation_requires_fuel() {
    check_precharge("return require('table.new')(0, 4096)", 100);
}

#[test]
fn native_argument_loops_require_fuel() {
    let numbers = ["65"; 64].join(",");
    for function in ["bit.band", "bit.bor", "bit.bxor", "math.max", "math.min"] {
        // Compiling the argument list is host setup; its load instructions cost one fuel each.
        check_precharge(&format!("return {function}({numbers})"), 75);
    }
    check_precharge(&format!("return string.char({numbers})"), 85);
}

#[test]
fn string_constant_intern_growth_reports_fuel_limit_not_memory() {
    use luagee::{Error, Limit};
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_memory(16 << 20)
            .with_fuel_per_call(2_000_000)
            .with_fuel_per_tick(2_000_000),
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("state");
    // Fill the string intern table close to its 512-entry growth threshold (initial capacity is 1024).
    lua.exec(
        "fill",
        b"pinned = {} for i = 1, 450 do pinned[i] = 'pre_' .. i end",
    )
    .expect("fill");
    let literals: String = (0..100)
        .map(|i| format!("'lit_{i}'"))
        .collect::<Vec<_>>()
        .join(",");
    let chunk = format!("return loadstring([[return {{{literals}}}]])");
    let loader = lua.load("loader", chunk.as_bytes()).expect("load");
    lua.pin(loader).expect("pin");
    // Sweep fuel budgets across the exact compile-time intern-growth boundary; every exhaustion must be FuelPerCall.
    let mut saw_fuel_limit = false;
    let mut saw_success = false;
    for budget in (200..=6_000).step_by(50) {
        let (res, _) = lua.call_with_budget(loader, &[], budget, Limit::FuelPerCall, false);
        match res {
            Err(Error::Limit(Limit::FuelPerCall)) => saw_fuel_limit = true,
            Ok(_) => {
                saw_success = true;
                break;
            }
            other => panic!("unexpected result at budget {budget}: {other:?}"),
        }
    }
    assert!(saw_fuel_limit && saw_success);
}
