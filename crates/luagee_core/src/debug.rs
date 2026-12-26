//! Shared `debug` library formatting constants and level/metadata helpers.

/// Header line emitted by `debug.traceback`.
pub const STACK_TRACEBACK_HEADER: &[u8] = b"stack traceback:";

/// `source` field reported for native/C functions in `debug.getinfo`.
pub const C_SOURCE: &[u8] = b"=[C]";

/// `short_src` field reported for native/C functions in `debug.getinfo`.
pub const C_SHORT_SRC: &str = "[C]";

/// `what` field reported for native/C functions in `debug.getinfo`.
pub const C_WHAT: &str = "C";

/// Clamps a signed `debug.traceback` level into a non-negative `usize`.
#[inline]
#[must_use]
pub fn traceback_level(level: i64) -> usize {
    if level < 0 {
        0
    } else {
        usize::try_from(level).unwrap_or(usize::MAX)
    }
}

/// Computes `(what, linedefined, lastlinedefined)` for `debug.getinfo`.
#[inline]
#[must_use]
pub const fn function_summary(defined: Option<(u32, u32)>) -> (&'static str, i64, i64) {
    match defined {
        None => (C_WHAT, -1, -1),
        Some((line, end_line)) => (
            if line == 0 { "main" } else { "Lua" },
            line as i64,
            end_line as i64,
        ),
    }
}
