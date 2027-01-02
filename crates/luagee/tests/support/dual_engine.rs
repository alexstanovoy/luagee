//! Shared discovery and header parser for the unified dual-engine regression corpus (`tests/dual_engine/`).
//!
//! Every `.lua` script (or `<subdir>/main.lua` multi-module workload) in `crates/luagee/tests/dual_engine/` is
//! compiled and executed on BOTH the `luagee` interpreter AND `luagee_aot` (`closed`, `open`, and `left-everywhere`)
//! under identical `Limits` and fuel budgets.
//!
//! Optional header directives (leading `-- key: value` lines before the first code line):
//! - `-- expect: ok` (default) | `-- expect: error <substring>` | `-- expect: limit <kind>`
//! - `-- limits: memory=<bytes> fuel=<units> string_length=<bytes>`
//! - `-- contract: in_contract` (default) | `-- contract: observes_gc`
//! - `-- gc_stress: yes` (default for `in_contract` without custom memory cap) | `-- gc_stress: no`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use luagee::{Limit, Limits};

#[allow(
    dead_code,
    clippy::duplicate_mod,
    reason = "shared between interpreter and AOT parity harnesses"
)]
#[path = "gc.rs"]
mod gc;

pub use gc::source_observes_gc;

/// Default ample fuel budget when a dual-engine script does not specify an explicit `fuel=<units>` cap.
pub const DEFAULT_DUAL_FUEL: u64 = 1 << 36;

/// Existing `crates/luagee/tests/*.rs` files and their pinned `#[test]` counts.
///
/// Any newly added pure-Lua regression belongs in `crates/luagee/tests/dual_engine/` so both engines verify it.
/// Adding a new `.rs` file or adding a new `#[test]` inside an existing legacy file fails the directory guard.
pub const ALLOWED_INTERP_TESTS: &[(&str, usize)] = &[
    ("collector_moves.rs", 1),
    ("corpus.rs", 5),
    ("dual_engine.rs", 1),
    ("faf_patterns.rs", 1),
    ("fuel_prices.rs", 17),
    ("function_upvalues.rs", 11),
    ("gc_finalizers.rs", 10),
    ("hash_key_independence.rs", 5),
    ("host_api.rs", 22),
    ("host_api_safety.rs", 19),
    ("host_collect.rs", 4),
    ("limits.rs", 32),
    ("loader.rs", 5),
    ("missing_field_chain.rs", 2),
    ("missing_reads.rs", 7),
    ("p0_security.rs", 31),
    ("p2_conformance.rs", 10),
    ("pointer_process.rs", 1),
    ("profile.rs", 15),
    ("public_api_lock.rs", 4),
    ("readme_example.rs", 2),
    ("sandbox.rs", 13),
    ("send_thread.rs", 5),
    ("stdlib_ext.rs", 11),
    ("string_buffer.rs", 11),
    ("suites.rs", 4),
    ("utf8.rs", 10),
    ("weak_tables.rs", 14),
    ("yield_continuations.rs", 30),
];

/// Allowed non-test subdirectories under `crates/luagee/tests/`.
///
/// Cargo builds `tests/<name>/main.rs` as an integration test target, so any unknown subdirectory
/// (or a `main.rs` inside an allowed directory) is rejected by the directory guard.
pub const ALLOWED_INTERP_TEST_DIRS: &[&str] = &[
    "conformance",
    "dual_engine",
    "host_api",
    "hostile",
    "suites",
    "support",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expectation {
    Ok,
    Error(String),
    Limit(Limit),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contract {
    InContract,
    ObservesGc,
}

#[derive(Clone, Debug)]
pub struct DualCase {
    pub name: String,
    pub path: PathBuf,
    pub folder: PathBuf,
    pub chunk: String,
    pub text: Vec<u8>,
    pub expectation: Expectation,
    pub limits: Limits,
    pub fuel_budget: u64,
    pub custom_memory: bool,
    pub custom_string_length: bool,
    pub contract: Contract,
    pub gc_stress: bool,
}

/// Returns true iff the main script or any sibling `.lua` module in a multi-module directory observes GC.
pub fn case_observes_gc(case: &DualCase) -> bool {
    if source_observes_gc(&case.text) {
        return true;
    }
    if case.chunk == "main.lua" {
        let mut stack = vec![case.folder.clone()];
        while let Some(dir) = stack.pop() {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                    } else if path.extension().is_some_and(|e| e == "lua")
                        && let Ok(bytes) = std::fs::read(&path)
                        && source_observes_gc(&bytes)
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Discovers every single-file `*.lua` and multi-module `<dir>/main.lua` case under `folder`, sorted by name.
pub fn discover(folder: &Path) -> Result<Vec<DualCase>, String> {
    let entries = std::fs::read_dir(folder)
        .map_err(|e| format!("failed to read {}: {e}", folder.display()))?;
    let mut targets: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|e| format!("failed to inspect {}: {e}", folder.display()))?
            .path();
        if path.is_dir() {
            let main = path.join("main.lua");
            if main.is_file() {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(|| format!("non-utf8 directory name: {}", path.display()))?
                    .to_owned();
                targets.push((name, main));
            } else {
                return Err(format!(
                    "dual_engine subdirectory {} is missing main.lua",
                    path.display()
                ));
            }
        } else if path.extension().is_some_and(|e| e == "lua") {
            let name = path
                .file_stem()
                .and_then(|n| n.to_str())
                .ok_or_else(|| format!("non-utf8 file name: {}", path.display()))?
                .to_owned();
            targets.push((name, path));
        } else {
            return Err(format!(
                "unexpected non-Lua entry in dual_engine directory: {}",
                path.display()
            ));
        }
    }
    targets.sort_by(|a, b| a.0.cmp(&b.0));

    let mut cases = Vec::with_capacity(targets.len());
    for (name, path) in targets {
        cases.push(parse_case(name, path)?);
    }
    Ok(cases)
}

fn parse_case(name: String, path: PathBuf) -> Result<DualCase, String> {
    let text =
        std::fs::read(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let folder = path
        .parent()
        .ok_or_else(|| format!("missing parent directory for {}", path.display()))?
        .to_owned();
    let chunk = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("non-utf8 chunk name: {}", path.display()))?
        .to_owned();

    let mut expectation = Expectation::Ok;
    let mut limits = Limits::DEFAULT;
    let mut fuel_budget = DEFAULT_DUAL_FUEL;
    let mut custom_memory = false;
    let mut custom_string_length = false;
    let mut contract = Contract::InContract;
    let mut explicit_gc_stress: Option<bool> = None;

    for raw_line in text.split(|&b| b == b'\n') {
        let line = String::from_utf8_lossy(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(comment) = trimmed.strip_prefix("--") else {
            break;
        };
        let directive = comment.trim();
        if let Some(rest) = directive.strip_prefix("expect:") {
            expectation = parse_expect(rest.trim(), &path)?;
        } else if let Some(rest) = directive.strip_prefix("limits:") {
            for token in rest.split_whitespace() {
                let (key, val) = token.split_once('=').ok_or_else(|| {
                    format!("{}: malformed limits token {token:?}", path.display())
                })?;
                match key {
                    "memory" => {
                        let bytes: usize = val.parse().map_err(|e| {
                            format!("{}: invalid memory={val:?}: {e}", path.display())
                        })?;
                        limits = limits.with_memory(bytes);
                        custom_memory = true;
                    }
                    "fuel" => {
                        fuel_budget = val.parse().map_err(|e| {
                            format!("{}: invalid fuel={val:?}: {e}", path.display())
                        })?;
                    }
                    "string_length" => {
                        let bytes: usize = val.parse().map_err(|e| {
                            format!("{}: invalid string_length={val:?}: {e}", path.display())
                        })?;
                        limits = limits.with_string_length(bytes);
                        custom_string_length = true;
                    }
                    other => {
                        return Err(format!("{}: unknown limits key {other:?}", path.display()));
                    }
                }
            }
        } else if let Some(rest) = directive.strip_prefix("contract:") {
            contract = match rest.trim() {
                "in_contract" => Contract::InContract,
                "observes_gc" => Contract::ObservesGc,
                other => {
                    return Err(format!(
                        "{}: unknown contract {other:?} (expected in_contract or observes_gc)",
                        path.display()
                    ));
                }
            };
        } else if let Some(rest) = directive.strip_prefix("gc_stress:") {
            explicit_gc_stress = Some(match rest.trim() {
                "yes" => true,
                "no" => false,
                other => {
                    return Err(format!(
                        "{}: unknown gc_stress {other:?} (expected yes or no)",
                        path.display()
                    ));
                }
            });
        }
    }

    limits = limits
        .with_fuel_per_call(fuel_budget)
        .with_fuel_per_tick(fuel_budget);
    limits
        .validate()
        .map_err(|e| format!("{}: invalid limits: {e}", path.display()))?;

    let gc_stress = explicit_gc_stress.unwrap_or(
        contract == Contract::InContract && !custom_memory && fuel_budget == DEFAULT_DUAL_FUEL,
    );

    Ok(DualCase {
        name,
        path,
        folder,
        chunk,
        text,
        expectation,
        limits,
        fuel_budget,
        custom_memory,
        custom_string_length,
        contract,
        gc_stress,
    })
}

fn parse_expect(rule: &str, path: &Path) -> Result<Expectation, String> {
    if rule == "ok" {
        return Ok(Expectation::Ok);
    }
    if let Some(sub) = rule.strip_prefix("error ") {
        let sub = sub.trim();
        if sub.is_empty() {
            return Err(format!("{}: empty error expectation", path.display()));
        }
        return Ok(Expectation::Error(sub.to_owned()));
    }
    if let Some(name) = rule.strip_prefix("limit ") {
        let limit = match name.trim() {
            "fuel_per_call" => Limit::FuelPerCall,
            "fuel_per_tick" => Limit::FuelPerTick,
            "memory" => Limit::Memory,
            "module_size" => Limit::ModuleSize,
            "scripts_size" => Limit::ScriptsSize,
            "module_count" => Limit::ModuleCount,
            other => {
                return Err(format!(
                    "{}: unknown limit expectation {other:?}",
                    path.display()
                ));
            }
        };
        return Ok(Expectation::Limit(limit));
    }
    Err(format!(
        "{}: unknown expect directive {rule:?}",
        path.display()
    ))
}

/// Audits `crates/luagee/tests/` so newly added pure-Lua regressions cannot land interpreter-only,
/// whether as a new `.rs` file, a new `tests/<name>/main.rs` subdirectory, or an added `#[test]`
/// inside an existing legacy test file.
pub fn audit_interp_test_directory(tests_dir: &Path) -> Result<(), String> {
    let entries = std::fs::read_dir(tests_dir)
        .map_err(|e| format!("failed to read {}: {e}", tests_dir.display()))?;
    let expected: BTreeMap<&str, usize> = ALLOWED_INTERP_TESTS.iter().copied().collect();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut unexpected = Vec::new();
    let mut unexpected_dirs = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("failed to read entry in {}: {e}", tests_dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            if !ALLOWED_INTERP_TEST_DIRS.contains(&name.as_str()) {
                unexpected_dirs.push(name);
            } else if path.join("main.rs").exists() {
                unexpected_dirs.push(format!("{name}/main.rs"));
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            if !expected.contains_key(name.as_str()) {
                unexpected.push(name);
            } else {
                let source = std::fs::read_to_string(&path)
                    .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
                seen.insert(name, count_test_attributes(&source));
            }
        }
    }
    if !unexpected_dirs.is_empty() {
        unexpected_dirs.sort();
        return Err(format!(
            "unexpected test subdirectory entry in {}: {:?}\n\
             Cargo compiles tests/<name>/main.rs as an interpreter-only test target; \
             place pure-Lua regressions in crates/luagee/tests/dual_engine/ instead.",
            tests_dir.display(),
            unexpected_dirs
        ));
    }
    if !unexpected.is_empty() {
        unexpected.sort();
        return Err(format!(
            "new interpreter-only test file(s) in {}: {:?}\n\
             Place pure-Lua regressions in crates/luagee/tests/dual_engine/ so both interpreter and AOT verify them \
             (or explicitly classify host-API-only Rust tests in ALLOWED_INTERP_TESTS).",
            tests_dir.display(),
            unexpected
        ));
    }
    let mut mismatches = Vec::new();
    for (&name, &pinned) in &expected {
        match seen.get(name) {
            None => mismatches.push(format!("{name}: missing file (pinned {pinned} tests)")),
            Some(&actual) if actual != pinned => mismatches.push(format!(
                "{name}: found {actual} test attribute(s), pinned {pinned}"
            )),
            Some(_) => {}
        }
    }
    if !mismatches.is_empty() {
        return Err(format!(
            "interpreter-only test count drift in {}:\n  {}\n\
             Place new pure-Lua regressions in crates/luagee/tests/dual_engine/ so both interpreter and AOT verify them \
             (or update ALLOWED_INTERP_TESTS only for host-API-only Rust tests).",
            tests_dir.display(),
            mismatches.join("\n  ")
        ));
    }
    Ok(())
}

/// Counts outer Rust test attributes (`#[test]`, `#[...::test]`, `#[cfg_attr(..., test)]`) in `source`,
/// ignoring comments and string/char literals.
pub fn count_test_attributes(source: &str) -> usize {
    let bytes = source.as_bytes();
    let mut i = 0;
    let mut count = 0;
    while i < bytes.len() {
        if let Some(next) = skip_non_code(bytes, i) {
            i = next;
            continue;
        }
        if bytes[i] == b'#' && bytes.get(i + 1) == Some(&b'[') {
            let start = i + 2;
            let mut j = start;
            let mut depth = 1usize;
            while j < bytes.len() && depth > 0 {
                if let Some(next) = skip_non_code(bytes, j) {
                    j = next;
                    continue;
                }
                match bytes[j] {
                    b'[' => depth += 1,
                    b']' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            if depth == 0 {
                let inner = &source[start..j - 1];
                if is_test_attr(inner) {
                    count += 1;
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    count
}

fn skip_non_code(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
        let mut j = i + 2;
        while j < bytes.len() && bytes[j] != b'\n' {
            j += 1;
        }
        return Some(j);
    }
    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
        let mut j = i + 2;
        let mut depth = 1usize;
        while j + 1 < bytes.len() && depth > 0 {
            if bytes[j] == b'/' && bytes[j + 1] == b'*' {
                depth += 1;
                j += 2;
            } else if bytes[j] == b'*' && bytes[j + 1] == b'/' {
                depth -= 1;
                j += 2;
            } else {
                j += 1;
            }
        }
        return Some(j);
    }
    // Raw string (`r"..."`, `r#"..."#`, `br"..."`, `br#"..."#`, `cr"..."`).
    let raw_r = if bytes[i] == b'r' && !prev_ident(bytes, i) {
        Some(i)
    } else if matches!(bytes[i], b'b' | b'c')
        && bytes.get(i + 1) == Some(&b'r')
        && !prev_ident(bytes, i)
    {
        Some(i + 1)
    } else {
        None
    };
    if let Some(r_pos) = raw_r {
        let mut hashes = 0usize;
        let mut j = r_pos + 1;
        while bytes.get(j) == Some(&b'#') {
            hashes += 1;
            j += 1;
        }
        if bytes.get(j) == Some(&b'"') {
            j += 1;
            while j < bytes.len() {
                if bytes[j] == b'"' {
                    let mut k = 0;
                    while k < hashes && bytes.get(j + 1 + k) == Some(&b'#') {
                        k += 1;
                    }
                    if k == hashes {
                        return Some(j + 1 + hashes);
                    }
                }
                j += 1;
            }
            return Some(bytes.len());
        }
    }
    // Normal or byte/c string literal.
    let str_q = if bytes[i] == b'"' {
        Some(i)
    } else if matches!(bytes[i], b'b' | b'c')
        && bytes.get(i + 1) == Some(&b'"')
        && !prev_ident(bytes, i)
    {
        Some(i + 1)
    } else {
        None
    };
    if let Some(q) = str_q {
        let mut j = q + 1;
        while j < bytes.len() {
            if bytes[j] == b'\\' {
                j += 2;
                continue;
            }
            if bytes[j] == b'"' {
                return Some(j + 1);
            }
            j += 1;
        }
        return Some(bytes.len());
    }
    // Byte or char literal (not a lifetime like `'a`).
    let chr_q = if bytes[i] == b'\'' {
        Some(i)
    } else if bytes[i] == b'b' && bytes.get(i + 1) == Some(&b'\'') && !prev_ident(bytes, i) {
        Some(i + 1)
    } else {
        None
    };
    if let Some(q) = chr_q {
        if bytes.get(q + 1) == Some(&b'\\') {
            let mut j = q + 2;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'\'' {
                    return Some(j + 1);
                }
                j += 1;
            }
        } else if bytes.get(q + 1).is_some() && bytes.get(q + 2) == Some(&b'\'') {
            return Some(q + 3);
        }
    }
    None
}

fn prev_ident(bytes: &[u8], i: usize) -> bool {
    i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_')
}

fn is_test_path(item: &str) -> bool {
    let item = item.trim();
    if item == "test" {
        return true;
    }
    let Some(prefix) = item.strip_suffix("::test") else {
        return false;
    };
    !prefix.is_empty()
        && prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':' || b.is_ascii_whitespace())
}

fn is_test_attr(attr: &str) -> bool {
    let trimmed = attr.trim();
    if is_test_path(trimmed) {
        return true;
    }
    let Some(rest) = trimmed.strip_prefix("cfg_attr") else {
        return false;
    };
    let rest = rest.trim_start();
    let Some(rest) = rest.strip_prefix('(') else {
        return false;
    };
    let Some(inside) = rest.strip_suffix(')') else {
        return false;
    };
    // Split top-level comma-separated arguments inside `cfg_attr(pred, attr1, attr2, ...)`.
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    for (idx, b) in inside.bytes().enumerate() {
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                parts.push(&inside[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&inside[start..]);
    parts.into_iter().skip(1).any(is_test_attr)
}
