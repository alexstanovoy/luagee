//! Input-driven fuel-budget sweep for Lua pattern matching (`string.find`, `string.match`, `string.gsub`,
//! `string.gmatch`): explores both short analyzed patterns (`<= 64` bytes) and long direct-`Matcher` patterns
//! (`> 64` bytes) across exact and input-chosen sub-budgets in `0..=full_cost`, checking that every sub-budget
//! below `full_cost` drains cleanly to `Limit::FuelPerCall` with zero panics or outcome drift.
#![no_main]

use libfuzzer_sys::arbitrary::{Result, Unstructured};
use libfuzzer_sys::fuzz_target;
use luagee::{Error, Keys, Limit, Lua};
use luagee_fuzz::{LIMITS, describe};

const KEYS: Keys = Keys {
    hash: [193, 271],
    random: 0,
};

const AMPLE_BUDGET: u64 = 25_000;

struct Probe {
    source: Vec<u8>,
    sub_budgets: [u16; 4],
}

fuzz_target!(|data: &[u8]| {
    let mut u = Unstructured::new(data);
    let Ok(probe) = build_probe(&mut u) else {
        return;
    };
    run_budget_sweep(&probe);
});

fn run_once(source: &[u8], budget: u64) -> Option<(String, bool, u64)> {
    let mut lua = Lua::new(LIMITS, KEYS).expect("an interpreter");
    let func = lua.load("pattern_fuel", source).ok()?;
    let (res, spent) = lua.call_with_budget(func, &[], budget, Limit::FuelPerCall, false);
    let is_oof = matches!(res, Err(Error::Limit(Limit::FuelPerCall)));
    let desc = describe(&lua, res);
    Some((desc, is_oof, spent))
}

fn run_budget_sweep(probe: &Probe) {
    let Some((expected, hit_oof, full_cost)) = run_once(&probe.source, AMPLE_BUDGET) else {
        return;
    };
    if hit_oof {
        assert_eq!(
            full_cost, AMPLE_BUDGET,
            "OOF at ample budget must drain fuel completely"
        );
        return;
    }
    if full_cost == 0 {
        return;
    }

    // Check critical boundaries (`0`, `1`, `full_cost / 2`, `full_cost - 1`, `full_cost`) plus
    // input-driven points in `0..=full_cost`.
    let mut budgets = Vec::with_capacity(9);
    budgets.push(0);
    if full_cost > 1 {
        budgets.push(1);
    }
    if full_cost > 2 {
        budgets.push(full_cost / 2);
    }
    budgets.push(full_cost - 1);
    budgets.push(full_cost);
    for &raw in &probe.sub_budgets {
        budgets.push(u64::from(raw) % (full_cost + 1));
    }
    budgets.sort_unstable();
    budgets.dedup();

    for budget in budgets {
        let (actual, is_oof, spent) =
            run_once(&probe.source, budget).expect("deterministic reload");
        if budget < full_cost {
            assert!(
                is_oof,
                "expected FuelPerCall at budget {budget}/{full_cost}, got {actual} (spent={spent})"
            );
            assert_eq!(
                spent, budget,
                "OOF must drain exact budget {budget}/{full_cost}, spent={spent}"
            );
        } else {
            assert_eq!(
                actual, expected,
                "outcome drift at exact full_cost {full_cost}: {actual} vs {expected}"
            );
            assert_eq!(
                spent, full_cost,
                "exact full_cost {full_cost} must spend exact fuel, spent={spent}"
            );
        }
    }
}

fn build_probe(u: &mut Unstructured) -> Result<Probe> {
    let subject = build_subject(u)?;
    let pattern = build_pattern(u)?;
    let op = u.int_in_range(0..=3)?;
    let source = match op {
        0 => {
            let init = u.int_in_range(-4..=8)?;
            format!("return string.find({subject}, {pattern}, {init}, false)")
        }
        1 => {
            let init = u.int_in_range(-4..=8)?;
            format!("return string.match({subject}, {pattern}, {init})")
        }
        2 => {
            let repl = build_replacement(u)?;
            let max = u.int_in_range(0..=6)?;
            format!("return string.gsub({subject}, {pattern}, {repl}, {max})")
        }
        _ => format!(
            "local n = 0 for a, b in string.gmatch({subject}, {pattern}) do n = n + 1 if n >= 8 then break end end return n"
        ),
    };
    let sub_budgets = [
        u.arbitrary().unwrap_or(0),
        u.arbitrary().unwrap_or(0),
        u.arbitrary().unwrap_or(0),
        u.arbitrary().unwrap_or(0),
    ];
    Ok(Probe {
        source: source.into_bytes(),
        sub_budgets,
    })
}

fn literal(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 4 + 2);
    out.push('"');
    for &b in bytes {
        out.push_str(&format!("\\{b}"));
    }
    out.push('"');
    out
}

fn build_subject(u: &mut Unstructured) -> Result<String> {
    const ALPHABET: &[u8] = b"abcdefghijklm0123()[]- \x00";
    let len = u.int_in_range(0..=48)?;
    let mut bytes = Vec::with_capacity(len);
    for _ in 0..len {
        if u.ratio(1, 5)? {
            bytes.push(u.arbitrary()?);
        } else {
            bytes.push(*u.choose(ALPHABET)?);
        }
    }
    Ok(literal(&bytes))
}

fn build_pattern(u: &mut Unstructured) -> Result<String> {
    const PIECES: [&[u8]; 32] = [
        b"%",
        b"%a",
        b"%d",
        b"%s",
        b"%w",
        b"%b()",
        b"%f[abc]",
        b"%f[%w]",
        b"%f[abcdefghijklm]",
        b"%1",
        b"%2",
        b"(",
        b")",
        b"()",
        b"[ab]",
        b"[abc]",
        b"[abcdefghijklm]",
        b"[a-m]",
        b"[^ab]",
        b"[",
        b"]",
        b"-",
        b"*",
        b"+",
        b"?",
        b".",
        b"^",
        b"$",
        b"a",
        b"b",
        b"%z",
        b"[a][a][a][a]",
    ];
    let mut bytes = Vec::new();
    // Mix short (<= 64 bytes -> analyzed path) and long (> 64 bytes -> direct `Matcher` fallback).
    if u.ratio(1, 3)? {
        let prefix_len = u.int_in_range(0..=16)?;
        bytes.extend(std::iter::repeat_n(b'a', prefix_len));
        let reps = u.int_in_range(4..=10)?;
        for _ in 0..reps {
            bytes.extend_from_slice(u.choose(&PIECES)?);
        }
    } else {
        for _ in 0..u.int_in_range(0..=12)? {
            if u.ratio(1, 6)? {
                bytes.push(u.arbitrary()?);
            } else {
                bytes.extend_from_slice(u.choose(&PIECES)?);
            }
        }
    }
    if bytes.len() > 160 {
        bytes.truncate(160);
    }
    Ok(literal(&bytes))
}

fn build_replacement(u: &mut Unstructured) -> Result<String> {
    Ok(match u.int_in_range(0..=3)? {
        0 => literal(b"X"),
        1 => literal(b"%0-%1%%"),
        2 => "{ a = 'A', b = 'B' }".to_owned(),
        _ => "function(a) return a end".to_owned(),
    })
}
