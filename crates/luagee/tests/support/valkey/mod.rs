//! Pure-Rust Valkey scripting mock host and `tests/unit/scripting.tcl` runner built on `luagee`.

pub mod engine;
pub mod json;
pub mod kv;
pub mod msgpack;
pub mod resp;
pub mod sha1;
pub mod struct_lib;
pub mod tcl;

use luagee::{Error, Limit, MathMode};

use self::engine::{VALKEY_KEYS, VALKEY_LIMITS, ValkeyEngine};
use self::resp::RespValue;

/// Verifies Valkey-specific `luagee` host invariants not covered by `scripting.tcl` alone:
/// `struct.pack`/`unpack`/`size`, deterministic `MathMode::Deterministic`, hard fuel limits on infinite loops,
/// and hard OOM memory caps.
pub fn verify_host_contracts() {
    // 1. `struct` library roundtrip (big/little endian, ints, float, double, fixed & NUL-terminated strings).
    let mut eng = ValkeyEngine::new(false).expect("valkey engine");
    let reply = eng
        .execute(&[
            b"eval".to_vec(),
            br#"
                local packed = struct.pack('>hI4fc3s', -123, 0x12345678, 1.5, 'abc', 'hi')
                local a, b, c, d, e, pos = struct.unpack('>hI4fc3s', packed)
                assert(a == -123 and b == 0x12345678 and c == 1.5 and d == 'abc' and e == 'hi')
                assert(pos == #packed + 1)
                assert(struct.size('>hI4f') == 10)
                return {a, b, d, e, struct.size('<d')}
            "#
            .to_vec(),
            b"0".to_vec(),
        ])
        .expect("struct eval");
    assert_eq!(
        reply,
        RespValue::Array(vec![
            RespValue::Integer(-123),
            RespValue::Integer(0x1234_5678),
            RespValue::bulk(b"abc"),
            RespValue::bulk(b"hi"),
            RespValue::Integer(8),
        ])
    );

    // 2. Fuel exhaustion terminates infinite loops uncatchably even inside `pcall`.
    let tight_fuel = VALKEY_LIMITS
        .with_fuel_per_call(50_000)
        .with_fuel_per_tick(50_000);
    let mut fuel_eng =
        ValkeyEngine::with_config(tight_fuel, VALKEY_KEYS, false).expect("fuel engine");
    let err = fuel_eng
        .execute(&[
            b"eval".to_vec(),
            b"pcall(function() while true do end end)".to_vec(),
            b"0".to_vec(),
        ])
        .expect_err("infinite loop must exhaust fuel");
    assert!(
        matches!(err, Error::Limit(Limit::FuelPerCall | Limit::FuelPerTick)),
        "expected fuel limit, got {err:?}"
    );
    // VM recovers cleanly on the next tick.
    let ok = fuel_eng
        .execute(&[
            b"eval".to_vec(),
            b"return 'recovered'".to_vec(),
            b"0".to_vec(),
        ])
        .expect("recovers after fuel exhaustion");
    assert_eq!(ok, RespValue::bulk(b"recovered"));

    // 3. Hard VM memory limit stops runaway allocations uncatchably.
    let tight_mem = VALKEY_LIMITS
        .with_memory(512 << 10)
        .with_fuel_per_call(5_000_000)
        .with_fuel_per_tick(5_000_000);
    let mut mem_eng =
        ValkeyEngine::with_config(tight_mem, VALKEY_KEYS, false).expect("memory engine");
    let err = mem_eng
        .execute(&[
            b"eval".to_vec(),
            b"pcall(function() local t = {} local s = string.rep('x', 4096) for i = 1, 10000 do t[i] = s .. i end end)"
                .to_vec(),
            b"0".to_vec(),
        ])
        .expect_err("memory bomb must hit memory cap");
    assert!(
        matches!(err, Error::Limit(Limit::Memory)),
        "expected memory limit, got {err:?}"
    );

    // 4. Deterministic math under `MathMode::Deterministic` produces identical bits across hash keys.
    let mut det_a = ValkeyEngine::with_config(
        VALKEY_LIMITS.with_math_mode(MathMode::Deterministic),
        luagee::Keys {
            hash: [11, 22],
            random: 99,
        },
        false,
    )
    .expect("det A");
    let mut det_b = ValkeyEngine::with_config(
        VALKEY_LIMITS.with_math_mode(MathMode::Deterministic),
        luagee::Keys {
            hash: [0xdead_beef, 0xcafe_babe],
            random: 99,
        },
        false,
    )
    .expect("det B");
    let script = br#"
        local out = {}
        local t = { b = math.sin(1.2345), a = math.exp(0.75), c = math.log(42.5), d = 2.5 ^ 3.7 }
        for k, v in pairs(t) do
            out[#out + 1] = k .. '=' .. string.format('%.17g', v)
        end
        out[#out + 1] = 'r=' .. tostring(math.random())
        return cjson.encode(out)
    "#;
    let ra = det_a
        .execute(&[b"eval".to_vec(), script.to_vec(), b"0".to_vec()])
        .expect("det A eval");
    let rb = det_b
        .execute(&[b"eval".to_vec(), script.to_vec(), b"0".to_vec()])
        .expect("det B eval");
    assert_eq!(
        ra, rb,
        "MathMode::Deterministic + pairs order must be hash-key independent"
    );

    // 5. Repeated EVAL does not leak Lua memory (memory plateaus completely between 5,000 and 10,000 calls).
    let mut leak_eng = ValkeyEngine::new(false).expect("leak check engine");
    for _ in 0..5_000 {
        let _ = leak_eng
            .execute(&[
                b"eval".to_vec(),
                b"return redis.call('incr', KEYS[1])".to_vec(),
                b"1".to_vec(),
                b"x".to_vec(),
            ])
            .expect("eval 1..5000");
    }
    leak_eng.lua.collect().expect("collect after 5000");
    let mem_5k = leak_eng.lua.memory();
    for _ in 0..5_000 {
        let _ = leak_eng
            .execute(&[
                b"eval".to_vec(),
                b"return redis.call('incr', KEYS[1])".to_vec(),
                b"1".to_vec(),
                b"x".to_vec(),
            ])
            .expect("eval 5001..10000");
    }
    leak_eng.lua.collect().expect("collect after 10000");
    let mem_10k = leak_eng.lua.memory();
    assert_eq!(
        mem_5k, mem_10k,
        "Lua memory must stay flat between 5k ({mem_5k}) and 10k ({mem_10k}) EVAL calls"
    );
}
