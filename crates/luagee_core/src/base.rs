//! Shared pure kernels, limits, and error messages for the base and coroutine libraries.

use crate::{Limit, Limits, number, shown};

/// The most values a library function returns or unpacks at once (Lua 5.1's C stack limit).
pub const MAX_RESULTS: usize = 8000;

/// Value of the `_VERSION` global.
pub const LUA_VERSION: &[u8] = b"Lua 5.1";

pub const ERR_ASSERTION_FAILED: &str = "assertion failed!";
pub const ERR_BAD_PROXY: &str = "boolean or proxy expected";
const ERR_LEVEL_NEGATIVE: &str = "level must be non-negative";
pub const ERR_INVALID_LEVEL: &str = "invalid level";
pub const ERR_SETFENV_CANNOT: &str = "'setfenv' cannot change environment of given object";
pub const ERR_PROTECTED_METATABLE: &str = "cannot change a protected metatable";
pub const ERR_NIL_OR_TABLE: &str = "nil or table expected";
pub const ERR_INVALID_NEXT_KEY: &str = "invalid key to 'next'";
pub const ERR_PRINT_TOSTRING: &str = "'tostring' must return a string to 'print'";
const ERR_INDEX_OUT_OF_RANGE: &str = "index out of range";
const ERR_BASE_OUT_OF_RANGE: &str = "base out of range";
pub const ERR_READER_MUST_RETURN_STRING: &str = "reader function must return a string";
pub const ERR_NO_STDIN: &str = "cannot open stdin: stdin is unavailable in sandbox";
pub const ERR_PRELOAD_MUST_BE_TABLE: &str = "'package.preload' must be a table";
pub const ERR_LOADERS_MUST_BE_TABLE: &str = "'package.loaders' must be a table";
pub const ERR_ERROR_IN_ERROR_HANDLING: &str = "error in error handling";

pub const ERR_COROUTINE_EXPECTED: &str = "coroutine expected";
pub const ERR_YIELD_OUTSIDE: &str = "attempt to yield from outside a coroutine";
pub const ERR_YIELD_BOUNDARY: &str = "attempt to yield across metamethod/C-call boundary";

pub const STATUS_SUSPENDED: &[u8] = b"suspended";
pub const STATUS_RUNNING: &[u8] = b"running";
pub const STATUS_NORMAL: &[u8] = b"normal";
pub const STATUS_DEAD: &[u8] = b"dead";

/// Parsed `collectgarbage` command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GcOption {
    Collect,
    Step,
    Count,
    NoOpZero,
    NoOpTuning,
}

/// Parses an optional `collectgarbage` option string (`None` defaults to `"collect"`).
pub fn parse_gc_option(option: Option<&[u8]>) -> Result<GcOption, String> {
    match option.unwrap_or(b"collect") {
        b"collect" => Ok(GcOption::Collect),
        b"step" => Ok(GcOption::Step),
        b"count" => Ok(GcOption::Count),
        b"stop" | b"restart" => Ok(GcOption::NoOpZero),
        b"setpause" | b"setstepmul" => Ok(GcOption::NoOpTuning),
        other => Err(format!("invalid option '{}'", shown(other))),
    }
}

/// `collectgarbage("count")` in KiB.
#[inline]
#[must_use]
pub fn gc_count_kb(memory_bytes: i64) -> f64 {
    number::div(memory_bytes as f64, 1024.0)
}

/// `gcinfo()` in whole KiB.
#[inline]
#[must_use]
pub const fn gcinfo_kb(memory_bytes: i64) -> i64 {
    memory_bytes / 1024
}

/// Formats an opaque object pointer identity (`0x` + 1-hex-digit type tag + 16 lowercase hex digits, 19 bytes)
/// shared by `tostring` and `string.format("%p", ...)` so object widths match across engines.
#[inline]
#[must_use]
pub fn format_object_identity(tag: u8, payload: u64) -> String {
    format!("0x{tag:x}{payload:016x}")
}

/// Resolves a numeric `select(n, ...)` index into how many leading values of `rest` to skip.
#[inline]
pub fn select_skip(n: i64, rest: usize) -> Result<usize, &'static str> {
    let rest_i64 = rest as i64;
    let first = if n < 0 { rest_i64 + n } else { n - 1 };
    if n == 0 || first < 0 {
        return Err(ERR_INDEX_OUT_OF_RANGE);
    }
    Ok(first.min(rest_i64) as usize)
}

/// Resolves a `getfenv`/`setfenv` numeric stack level into a non-negative level index.
#[inline]
pub fn parse_env_level(n: f64) -> Result<usize, &'static str> {
    if !n.is_finite() || n >= (i64::MAX as f64) {
        return Err(ERR_INVALID_LEVEL);
    }
    if n <= -1.0 {
        return Err(ERR_LEVEL_NEGATIVE);
    }
    let level = number::truncate(n);
    if level < 0 {
        return Err(ERR_LEVEL_NEGATIVE);
    }
    usize::try_from(level).map_err(|_| ERR_INVALID_LEVEL)
}

/// Validates an explicit `tonumber(s, base)` radix (`2..=36`).
#[inline]
pub const fn check_tonumber_base(base: i64) -> Result<u32, &'static str> {
    if base >= 2 && base <= 36 {
        Ok(base as u32)
    } else {
        Err(ERR_BASE_OUT_OF_RANGE)
    }
}

/// Converts a dotted Lua module name into a slash-separated module path.
#[must_use]
pub fn module_path(name: &[u8]) -> Vec<u8> {
    name.iter()
        .map(|&c| if c == b'.' { b'/' } else { c })
        .collect()
}

/// Returns the `_PACKAGE` prefix of a dotted module name (including the trailing `.`, or empty).
#[inline]
#[must_use]
pub fn module_package_prefix(name: &[u8]) -> &[u8] {
    match name.iter().rposition(|&c| c == b'.') {
        Some(dot) => &name[..=dot],
        None => b"",
    }
}

/// Failure detected before parsing a source chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourcePrecheckError {
    Bytecode(String),
    Limit(Limit),
}

/// Enforces bytecode rejection and `module_size` / `scripts_size` / `module_count` before parsing `source`.
/// Returns the updated `scripts_loaded` total on success.
pub fn precheck_source(
    source: &[u8],
    chunk: &str,
    limits: &Limits,
    scripts_loaded: usize,
    modules_loaded: u32,
) -> Result<usize, SourcePrecheckError> {
    if source.first() == Some(&0x1b) {
        return Err(SourcePrecheckError::Bytecode(format_bytecode_error(chunk)));
    }
    if source.len() > limits.module_size {
        return Err(SourcePrecheckError::Limit(Limit::ModuleSize));
    }
    let next_scripts = scripts_loaded.saturating_add(source.len());
    if next_scripts > limits.scripts_size {
        return Err(SourcePrecheckError::Limit(Limit::ScriptsSize));
    }
    if modules_loaded >= limits.module_count {
        return Err(SourcePrecheckError::Limit(Limit::ModuleCount));
    }
    Ok(next_scripts)
}

#[must_use]
fn format_bytecode_error(chunk: &str) -> String {
    format!("{chunk}: cannot load bytecode: only source text is accepted")
}

#[must_use]
pub fn format_module_not_found(name: &[u8]) -> String {
    format!("module '{}' not found", shown(name))
}

#[must_use]
pub fn format_module_not_found_header(name: &[u8]) -> String {
    format!("module '{}' not found:", shown(name))
}

#[must_use]
pub fn format_no_preload(name: &[u8]) -> String {
    format!("\n\tno field package.preload['{}']", shown(name))
}

#[must_use]
pub fn format_loader_miss(path: &[u8], reason: &str) -> String {
    if reason.starts_with("module '") && reason.ends_with("' not found") {
        format!("\n\tno module '{}'", shown(path))
    } else {
        format!("\n\t{reason}")
    }
}

#[must_use]
pub fn format_error_loading_module(name: &[u8], message: &str) -> String {
    format!("error loading module '{}':\n\t{message}", shown(name))
}

#[must_use]
pub fn format_cannot_open(name: &[u8], reason: &str) -> String {
    format!("cannot open '{}': {reason}", shown(name))
}

#[must_use]
pub fn format_require_loop(name: &[u8]) -> String {
    format!("loop or previous error loading module '{}'", shown(name))
}

#[must_use]
pub fn format_module_conflict(name: &[u8]) -> String {
    format!("name conflict for module '{}'", shown(name))
}
