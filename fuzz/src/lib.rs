//! What the fuzz targets share: the small limits every input runs under, an interpreter that records what a script
//! printed, and an allocator that counts the bytes really held, to check the interpreter's own count against.
#![allow(unsafe_code)]

pub mod generate;
#[path = "../../crates/luagee/tests/support/fuzz_oracle.rs"]
mod fuzz_oracle;
#[path = "../../crates/luagee/tests/support/host_api.rs"]
mod host_api;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};

use luagee::{Error, Keys, Limits, Lua, Value};

/// Small bounds, so each input ends fast.
pub const LIMITS: Limits = fuzz_oracle::FUZZ_LIMITS;

/// [`LIMITS`] with the most upvalues a function may have: what the targets that only look for crashes and broken
/// bounds run under, so the widest upvalue index and the largest closures are fuzzed too. The targets that compare
/// runs with another interpreter's (stock Lua's and LuaJIT's limit is 60) keep [`LIMITS`].
pub const WIDE_LIMITS: Limits = LIMITS.with_function_upvalues(u8::MAX);

/// The bytes the process really holds beyond what the interpreter counts may not pass this: its count is an estimate
/// (a `Vec` may hold up to twice what it uses), plus the parser's and compiler's passing buffers and the fuzzer's own.
pub const REAL_MEMORY_BOUND: usize = 3 * LIMITS.memory + (16 << 20);

/// The system allocator, counting the bytes held and their peak.
pub struct Counting;

static HELD: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system allocator with the caller's arguments unchanged; only counters are added.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc`'s contract, which `System::alloc` shares.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            let held = HELD.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(held, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `dealloc`'s contract, which `System::dealloc` shares.
        unsafe { System.dealloc(pointer, layout) };
        HELD.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller upholds `realloc`'s contract, which `System::realloc` shares.
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            if new_size >= layout.size() {
                let held = HELD.fetch_add(new_size - layout.size(), Ordering::Relaxed) + new_size
                    - layout.size();
                PEAK.fetch_max(held, Ordering::Relaxed);
            } else {
                HELD.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
            }
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Measures the peak of the bytes really held while `f` runs, above what was held when it started.
pub fn peak_while<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let base = HELD.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let result = f();
    (result, PEAK.load(Ordering::Relaxed) - base)
}

/// An interpreter under [`LIMITS`] whose `print` writes into the returned buffer, and whose modules all read
/// `return ...`.
pub fn interpreter(keys: Keys) -> (Lua, Arc<Mutex<Vec<u8>>>) {
    interpreter_under(LIMITS, keys)
}

fn interpreter_under(limits: Limits, keys: Keys) -> (Lua, Arc<Mutex<Vec<u8>>>) {
    let mut lua = Lua::new(limits, keys).expect("an interpreter");
    let printed = Arc::new(Mutex::new(Vec::new()));
    let sink = printed.clone();
    lua.set_print(Box::new(move |line| {
        let mut sink = sink.lock().unwrap();
        // The printed output is bounded too: a script may print in a loop until its fuel runs out.
        if sink.len() < 1 << 20 {
            sink.extend_from_slice(line);
        }
    }));
    lua.set_loader(|_: &luagee::ModuleName| Some(b"return ...".to_vec()));
    (lua, printed)
}

/// Everything a run of a chunk shows from outside: what it printed, how it ended, and the interpreter's counts.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub printed: Vec<u8>,
    pub ended: String,
    pub fuel_left: u64,
    pub memory: usize,
}

/// Loads and runs a chunk in a fresh interpreter with these keys. The chunk is named `stdin`, as reference
/// interpreters name a chunk they read from their standard input, so error positions read alike.
pub fn run(source: &[u8], keys: Keys) -> Outcome {
    let (mut lua, printed) = interpreter(keys);
    let ended = lua.exec("stdin", source);
    let ended = describe(&lua, ended);
    let printed = printed.lock().unwrap().clone();
    Outcome {
        printed,
        ended,
        fuel_left: lua.tick_fuel_left(),
        memory: lua.memory(),
    }
}

/// How a call ended, as text: its results (strings and numbers shown, other values by kind), or its error.
pub fn describe(lua: &Lua, ended: Result<Vec<Value>, Error>) -> String {
    match ended {
        Ok(values) => {
            let shown: Vec<String> = values
                .iter()
                .map(|value| match value {
                    Value::String(_) => {
                        format!(
                            "{:?}",
                            String::from_utf8_lossy(lua.bytes(*value).expect("a string"))
                        )
                    }
                    Value::Number(n) => luagee::number::format(*n),
                    other => format!("{other:?}")
                        .split('(')
                        .next()
                        .unwrap_or("value")
                        .to_owned(),
                })
                .collect();
            format!("ok {}", shown.join(" "))
        }
        Err(error) => format!("{error:?}"),
    }
}

/// The keys the single-run targets use.
pub const KEYS: Keys = Keys {
    hash: [1, 2],
    random: 3,
};

/// Runs a chunk under [`WIDE_LIMITS`] and checks what the sandbox promises whatever it does: no panic (the fuzzer catches one), memory as
/// counted under the ceiling and as really held near it, a collection afterwards that leaves at most the cap (or
/// ends in the memory limit), and an interpreter that still runs a function within a few ticks (a collection the
/// script left under way may take a call's fuel or two first).
pub fn check_run(source: &[u8]) {
    let (lua, _) = interpreter_under(WIDE_LIMITS, KEYS);
    check_interpreter(lua, source, 1);
}

/// Exercises the external callback surface under both collection schedules, selected by input bytes.
pub fn check_host(source: &[u8]) {
    let (mut lua, _) = interpreter_under(WIDE_LIMITS, KEYS);
    host_api::install(&mut lua).expect("callbacks fit");
    lua.set_gc_stress(match source.first().map(|n| n % 3) {
        Some(1) => luagee::GcStress::Full,
        Some(2) => luagee::GcStress::Incremental,
        _ => luagee::GcStress::Off,
    });
    check_interpreter(lua, source, 2);
}

fn check_interpreter(mut lua: Lua, source: &[u8], repetitions: usize) {
    fuzz_oracle::survives_with(&mut lua, |lua| {
        let (_, peak) = peak_while(|| {
            for attempt in 0..repetitions {
                if attempt > 0 {
                    lua.begin_tick();
                }
                let _ = lua.exec("fuzz", source);
            }
        });
        if peak > REAL_MEMORY_BOUND {
            return Err(format!(
                "really held {peak} bytes at the peak, counting {} at the end",
                lua.memory()
            ));
        }
        Ok(())
    })
    .unwrap_or_else(|err| panic!("{err}"));
}

/// Known documented differences between `luagee` and the reference LuaJIT 2.1 interpreter
/// (`docs/features.md`, "Known behavioral differences from LuaJIT").
pub fn known_differential_difference(
    source: &str,
    ours: &[u8],
    theirs: &[u8],
) -> Option<&'static str> {
    // LuaJIT's `lj_ffh_coroutine_wrap_err` passes wrapped string errors as C strings (`const char *`)
    // to `lj_err_callermsg`, truncating at the first NUL byte. PUC Lua 5.1 and `luagee` preserve
    // embedded NUL bytes in wrapped string errors.
    if source.contains("coroutine.wrap") && only_differs_by_wrapped_error_nul(ours, theirs) {
        return Some("LuaJIT coroutine.wrap truncates wrapped string errors at NUL");
    }
    None
}

fn only_differs_by_wrapped_error_nul(ours: &[u8], theirs: &[u8]) -> bool {
    let mut ours_lines = ours.split(|&b| b == b'\n');
    let mut theirs_lines = theirs.split(|&b| b == b'\n');
    let mut saw_diff = false;
    loop {
        match (ours_lines.next(), theirs_lines.next()) {
            (Some(o), Some(t)) => {
                if o == t {
                    continue;
                }
                if !o.starts_with(b"false ") {
                    return false;
                }
                let Some(nul) = o.iter().position(|&b| b == 0) else {
                    return false;
                };
                if &o[..nul] != t {
                    return false;
                }
                saw_diff = true;
            }
            (None, None) => return saw_diff,
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::known_differential_difference;

    #[test]
    fn matches_wrapped_coroutine_nul_truncation() {
        let src = "local co = coroutine.wrap(function() error(\"\\0z\") end)\nout(pcall(co))\n";
        let ours = b"220\nfalse stdin:357: \x00z\n0 1 2\n";
        let theirs = b"220\nfalse stdin:357: \n0 1 2\n";
        assert!(known_differential_difference(src, ours, theirs).is_some());

        let ours_prefix = b"false stdin:10: abc\x00z\n";
        let theirs_prefix = b"false stdin:10: abc\n";
        assert!(known_differential_difference(src, ours_prefix, theirs_prefix).is_some());
    }

    #[test]
    fn rejects_unrelated_differences() {
        let wrap_src = "coroutine.wrap(function() end)";
        let plain_src = "error(\"\\0z\")";
        // Missing coroutine.wrap in source.
        assert!(
            known_differential_difference(
                plain_src,
                b"false stdin:1: \x00z\n",
                b"false stdin:1: \n"
            )
            .is_none()
        );
        // Identical output is not a difference.
        assert!(known_differential_difference(wrap_src, b"ok\n", b"ok\n").is_none());
        // Mismatch before the NUL byte.
        assert!(
            known_differential_difference(
                wrap_src,
                b"false stdin:358: \x00z\n",
                b"false stdin:357: \n"
            )
            .is_none()
        );
        // Non-error line with embedded NUL.
        assert!(known_differential_difference(wrap_src, b"true \x00z\n", b"true \n").is_none());
        // Different line counts.
        assert!(
            known_differential_difference(
                wrap_src,
                b"false stdin:1: \x00z\nextra\n",
                b"false stdin:1: \n"
            )
            .is_none()
        );
        // Non-NUL mismatch on another line.
        assert!(
            known_differential_difference(
                wrap_src,
                b"1\nfalse stdin:1: \x00z\n",
                b"2\nfalse stdin:1: \n"
            )
            .is_none()
        );
    }
}
