//! Factorio data-stage (`core` + `base`, 131K+ LOC) deterministic stress harness for `luagee`.
//!
//! Runs the full Factorio data-stage pipeline under `MathMode::Deterministic` on both native targets and
//! `wasm32-wasip1` (`wasmtime`):
//!   `core/lualib/dataloader.lua` -> `core/data.lua` -> `base/data.lua` -> `base/data-updates.lua`
//!   (and `base/data-final-fixes.lua` if present).
//!
//! Computes two deterministic SHA-256 digests of the resulting `data.raw` prototype tree:
//!   - `raw_pairs_sha256`: canonical DFS in `pairs()` insertion order with raw IEEE-754 binary64 bits
//!     (verifies hash-key independence, native vs wasm32 bit-identity, and GC-stress determinism).
//!   - `sorted_sha256`: canonical DFS with keys sorted lexicographically and `%.14g` normalized numbers
//!     (verifies exact structural and value equivalence against reference C Lua / LuaJIT).
//!
//! Usage:
//!   factorio_suite [--hash-key H0,H1] [--gc-stress off|incremental|full] [--verify-all]
//!                  <factorio-data-dir> <serpent.lua>

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Instant;

use luagee::{GcStress, Keys, Limits, Loader, Lua, MathMode, ModuleName, TableId, Value, Vm};

/// Factorio data-stage builds tens of thousands of deep prototype tables and compiles ~150 Lua modules
/// totaling >131K LOC. Keep hard bounds finite while leaving ample headroom for `GcStress`.
const FACTORIO_LIMITS: Limits = Limits::DEFAULT
    .with_fuel_per_call(1 << 34)
    .with_fuel_per_tick(1 << 35)
    .with_memory(512 << 20)
    .with_scripts_size(64 << 20)
    .with_module_size(4 << 20)
    .with_module_count(4096)
    .with_math_mode(MathMode::Deterministic);

const DEFAULT_HASH_A: [u64; 2] = [0x0102_0304_0506_0708, 0x090a_0b0c_0d0e_0f10];
const DEFAULT_HASH_B: [u64; 2] = [0xdead_beef_cafe_babe, 0x1337_c0de_feed_face];
const RANDOM_SEED: u64 = 0x4641_4354_4f52_494f;

/// Factorio 2.1.x data-stage host globals (`defines`, `mods`, `feature_flags`, `table_size`, `log`).
/// `defines.prototypes` is populated dynamically from `core/lualib/prototype-hierarchy.lua` right after this chunk.
const FACTORIO_PRELUDE: &str = r#"
mods = { base = "2.1.26" }

feature_flags = {
    quality = false,
    rail_bridges = false,
    space_travel = false,
    spoiling = false,
    freezing = false,
    segmented_units = false,
    expansion_shaders = false,
}

function table_size(t)
    local count = 0
    for _ in pairs(t) do
        count = count + 1
    end
    return count
end

function log(_)
end

defines = {
    constant = {
        default_icon_size = 64,
    },
    direction = {
        north = 0,
        northnortheast = 1,
        northeast = 2,
        eastnortheast = 3,
        east = 4,
        eastsoutheast = 5,
        southeast = 6,
        southsoutheast = 7,
        south = 8,
        southsouthwest = 9,
        southwest = 10,
        westsouthwest = 11,
        west = 12,
        westnorthwest = 13,
        northwest = 14,
        northnorthwest = 15,
    },
    build_check_type = {
        script = 0,
        manual = 1,
        manual_ghost = 2,
        script_ghost = 3,
        blueprint_ghost = 4,
        ghost_revive = 5,
    },
    build_mode = {
        normal = 0,
        forced = 1,
        superforced = 2,
    },
    command = {
        attack = 1,
        go_to_location = 2,
        compound = 3,
        group = 4,
        attack_area = 5,
        wander = 6,
        flee = 8,
        stop = 9,
        build_base = 7,
    },
    controllers = {
        ghost = 0,
        character = 1,
        god = 2,
        editor = 4,
        cutscene = 6,
        spectator = 5,
        remote = 7,
    },
    events = {
        on_tick = 0,
        on_gui_click = 1,
        on_research_finished = 2,
        on_rocket_launched = 3,
        on_entity_renamed = 4,
        on_space_platform_changed_state = 5,
    },
    input_method = {
        keyboard_and_mouse = 0,
        game_controller = 1,
    },
    inventory = {
        fuel = 1,
        burnt_result = 6,
        chest = 1,
        furnace_source = 2,
        furnace_result = 3,
        furnace_modules = 4,
        character_main = 1,
        character_guns = 3,
        character_ammo = 4,
        character_armor = 5,
        character_vehicle = 7,
        character_trash = 8,
        god_main = 2,
        editor_main = 1,
        editor_guns = 3,
        editor_ammo = 4,
        editor_armor = 5,
        roboport_robot = 1,
        roboport_material = 2,
        robot_cargo = 1,
        robot_repair = 2,
        assembling_machine_input = 2,
        assembling_machine_output = 3,
        assembling_machine_modules = 4,
        crafter_input = 2,
        crafter_output = 3,
        crafter_modules = 4,
        lab_input = 2,
        lab_modules = 3,
        mining_drill_modules = 2,
        item_main = 1,
        rocket_silo_rocket = 5,
        rocket_silo_result = 6,
        car_trunk = 2,
        car_ammo = 3,
        cargo_wagon = 1,
        turret_ammo = 1,
        beacon_modules = 1,
        character_corpse = 1,
        artillery_turret_ammo = 1,
        artillery_wagon_ammo = 1,
    },
    logistic_member_index = {
        logistic_container = 0,
        vehicle_storage = 1,
        character_requester = 0,
        character_storage = 1,
        character_provider = 2,
        generic_on_off_behavior = 0,
        circuit_network = 1,
    },
    shooting = {
        not_shooting = 0,
        shooting_enemies = 1,
        shooting_selected = 2,
    },
    wire_connector_id = {
        circuit_red = 1,
        circuit_green = 2,
        combinator_input_red = 1,
        combinator_input_green = 2,
        combinator_output_red = 3,
        combinator_output_green = 4,
        pole_copper = 5,
        power_switch_left_copper = 5,
        power_switch_right_copper = 6,
    },
    prototypes = {},
}
"#;

/// Populates `defines.prototypes` from `core/lualib/prototype-hierarchy.lua` in deterministic order.
const POPULATE_PROTOTYPE_DEFINES: &str = r#"
local hierarchy = require("prototype-hierarchy")
local function collect_types(node, out)
    for name, child in pairs(node) do
        if name ~= "_abstract" and type(child) == "table" then
            if not child._abstract then
                out[name] = 0
            end
            collect_types(child, out)
        end
    end
end
for top_name, subtree in pairs(hierarchy) do
    local bucket = {}
    if type(subtree) == "table" then
        if not subtree._abstract then
            bucket[top_name] = 0
        end
        collect_types(subtree, bucket)
    end
    defines.prototypes[top_name] = bucket
end
"#;

/// Clears `package.loaded` between Factorio mod stages, matching Factorio's mod isolation rules.
const CLEAR_PACKAGE_LOADED: &str = r#"
for k in pairs(package.loaded) do
    package.loaded[k] = nil
end
"#;

/// Deterministic sprite-sheet metadata stub for stripped `*/graphics/*` descriptors in `wube/factorio-data`.
const SPRITE_STUB_SOURCE: &[u8] =
    b"return { width = 64, height = 64, shift = {0, 0}, line_length = 8, frames = 64 }\n";

/// Deterministic empty table stub for stripped `*/menu-simulations/*` modules in `wube/factorio-data`.
const EMPTY_TABLE_STUB_SOURCE: &[u8] = b"return {}\n";

struct FactorioLoader {
    root: PathBuf,
    current_mod: Rc<RefCell<String>>,
    files_loaded: Rc<RefCell<BTreeSet<String>>>,
    stubs_synthesized: Rc<RefCell<BTreeSet<String>>>,
    long_aliases: Rc<RefCell<std::collections::BTreeMap<String, String>>>,
}

impl FactorioLoader {
    fn resolve_file(&self, raw: &str) -> Option<(String, PathBuf)> {
        let (explicit_mod, rest) = if let Some(r) = raw.strip_prefix("__core__/") {
            (Some("core"), r)
        } else if let Some(r) = raw.strip_prefix("__base__/") {
            (Some("base"), r)
        } else {
            (None, raw)
        };

        let mut candidates = Vec::new();
        if let Some(mod_name) = explicit_mod {
            candidates.push(format!("{mod_name}/{rest}.lua"));
        } else {
            let cur = self.current_mod.borrow().clone();
            candidates.push(format!("{cur}/{rest}.lua"));
            candidates.push(format!("core/lualib/{rest}.lua"));
            candidates.push(format!("core/{rest}.lua"));
        }

        for rel in candidates {
            let path = self.root.join(&rel);
            if path.is_file() {
                return Some((rel, path));
            }
        }
        None
    }
}

impl Loader for FactorioLoader {
    fn load(&mut self, module: &ModuleName) -> Option<Vec<u8>> {
        let key = module.to_string();
        let name = self.long_aliases.borrow().get(&key).cloned().unwrap_or(key);
        if let Some((rel, path)) = self.resolve_file(&name) {
            if let Ok(bytes) = std::fs::read(&path) {
                self.files_loaded.borrow_mut().insert(rel);
                return Some(normalize_lua52_call_newlines(&bytes));
            }
        }
        // `wube/factorio-data` publishes Lua prototypes without binary graphics / menu-simulation assets.
        if name.contains("/graphics/") || name.starts_with("graphics/") {
            self.stubs_synthesized.borrow_mut().insert(name);
            return Some(SPRITE_STUB_SOURCE.to_vec());
        }
        if name.contains("/menu-simulations/") || name.starts_with("menu-simulations/") {
            self.stubs_synthesized.borrow_mut().insert(name);
            return Some(EMPTY_TABLE_STUB_SOURCE.to_vec());
        }
        None
    }
}

/// Factorio runs on a Lua 5.2 fork that allows a newline before `(` in a function call (`data:extend\n({...})`),
/// whereas Lua 5.1 / LuaJIT 2.1 reject that as "ambiguous syntax (function call x new statement)".
/// This deterministic, string- and comment-aware shim moves such newlines immediately after `(` (`data:extend(\n{...})`),
/// preserving line numbers without touching the downloaded `wube/factorio-data` files on disk.
fn normalize_lua52_call_newlines(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0;
    let n = src.len();
    // Output position right after the last callable token, if any, plus whether a newline has occurred since.
    let mut callable_at: Option<(usize, bool)> = None;

    while i < n {
        let b = src[i];
        // Short string literal: '...' or "..."
        if b == b'"' || b == b'\'' {
            let quote = b;
            out.push(b);
            i += 1;
            while i < n {
                let c = src[i];
                out.push(c);
                i += 1;
                if c == b'\\' && i < n {
                    out.push(src[i]);
                    i += 1;
                } else if c == quote {
                    break;
                }
            }
            callable_at = None;
            continue;
        }
        // Long string literal: [=[...]=]
        if b == b'[' {
            if let Some(eqs) = long_bracket_open(src, i) {
                let end = find_long_bracket_close(src, i + 2 + eqs, eqs);
                out.extend_from_slice(&src[i..end]);
                i = end;
                callable_at = None;
                continue;
            }
        }
        // Comments: --[[...]] or --...\n (do not clear `callable_at`).
        if b == b'-' && src.get(i + 1) == Some(&b'-') {
            if let Some(eqs) = long_bracket_open(src, i + 2) {
                let end = find_long_bracket_close(src, i + 4 + eqs, eqs);
                if src[i..end].contains(&b'\n') {
                    if let Some((_, ref mut has_nl)) = callable_at {
                        *has_nl = true;
                    }
                }
                out.extend_from_slice(&src[i..end]);
                i = end;
            } else {
                while i < n && src[i] != b'\n' {
                    out.push(src[i]);
                    i += 1;
                }
            }
            continue;
        }
        // Whitespace (do not clear `callable_at`, just record if a newline passed).
        if b.is_ascii_whitespace() {
            if b == b'\n' {
                if let Some((_, ref mut has_nl)) = callable_at {
                    *has_nl = true;
                }
            }
            out.push(b);
            i += 1;
            continue;
        }
        // Opening `(` after a newline following a callable token: move `(` right after the callee.
        if b == b'(' {
            if let Some((pos, true)) = callable_at {
                out.insert(pos, b'(');
            } else {
                out.push(b'(');
            }
            callable_at = None;
            i += 1;
            continue;
        }
        // Identifiers / keywords
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < n && (src[i].is_ascii_alphanumeric() || src[i] == b'_') {
                i += 1;
            }
            let word = &src[start..i];
            out.extend_from_slice(word);
            let is_callable = !matches!(
                word,
                b"and"
                    | b"break"
                    | b"do"
                    | b"else"
                    | b"elseif"
                    | b"end"
                    | b"false"
                    | b"for"
                    | b"function"
                    | b"goto"
                    | b"if"
                    | b"in"
                    | b"local"
                    | b"nil"
                    | b"not"
                    | b"or"
                    | b"repeat"
                    | b"return"
                    | b"then"
                    | b"true"
                    | b"until"
                    | b"while"
            );
            callable_at = is_callable.then_some((out.len(), false));
            continue;
        }
        // Punctuation / numbers
        out.push(b);
        callable_at = matches!(b, b')' | b']').then_some((out.len(), false));
        i += 1;
    }
    out
}

fn long_bracket_open(src: &[u8], pos: usize) -> Option<usize> {
    if src.get(pos) != Some(&b'[') {
        return None;
    }
    let mut j = pos + 1;
    while src.get(j) == Some(&b'=') {
        j += 1;
    }
    if src.get(j) == Some(&b'[') {
        Some(j - pos - 1)
    } else {
        None
    }
}

fn find_long_bracket_close(src: &[u8], mut i: usize, eqs: usize) -> usize {
    let n = src.len();
    while i < n {
        if src[i] == b']' && i + 1 + eqs < n {
            let mut ok = true;
            for k in 0..eqs {
                if src[i + 1 + k] != b'=' {
                    ok = false;
                    break;
                }
            }
            if ok && src[i + 1 + eqs] == b']' {
                return i + 2 + eqs;
            }
        }
        i += 1;
    }
    n
}

struct RunSummary {
    raw_pairs_sha256: String,
    sorted_sha256: String,
    categories: usize,
    prototypes: usize,
    files_loaded: usize,
    stubs_synthesized: usize,
    fuel_spent: u64,
    peak_memory: usize,
    final_memory: usize,
    elapsed_ms: u128,
}

fn run_factorio(
    root: &Path,
    serpent_path: &Path,
    hash_key: [u64; 2],
    gc_stress: GcStress,
    dump_sorted: Option<&Path>,
) -> Result<RunSummary, String> {
    let began = Instant::now();
    let keys = Keys {
        hash: hash_key,
        random: RANDOM_SEED,
    };
    let mut lua = Lua::new(FACTORIO_LIMITS, keys).map_err(|e| format!("Lua::new failed: {e}"))?;
    lua.set_gc_stress(gc_stress);

    let current_mod = Rc::new(RefCell::new("core".to_owned()));
    let files_loaded = Rc::new(RefCell::new(BTreeSet::new()));
    let stubs_synthesized = Rc::new(RefCell::new(BTreeSet::new()));
    let long_aliases: Rc<RefCell<std::collections::BTreeMap<String, String>>> =
        Rc::new(RefCell::new(std::collections::BTreeMap::new()));
    let long_reverse: Rc<RefCell<std::collections::BTreeMap<String, String>>> =
        Rc::new(RefCell::new(std::collections::BTreeMap::new()));
    lua.set_loader(FactorioLoader {
        root: root.to_path_buf(),
        current_mod: Rc::clone(&current_mod),
        files_loaded: Rc::clone(&files_loaded),
        stubs_synthesized: Rc::clone(&stubs_synthesized),
        long_aliases: Rc::clone(&long_aliases),
    });

    // Temporary workaround: luagee's `stdlib/base.rs::read_module` truncates module names > 60 bytes via
    // `shown()` before `ModuleName::from_str`. Map >60-byte module names to short deterministic aliases so
    // they still load through `luagee::require` and `FactorioLoader` until `read_module` parses raw names.
    let aliases_fwd = Rc::clone(&long_aliases);
    let aliases_rev = Rc::clone(&long_reverse);
    let alias_fn = lua
        .function(
            "__factorio_alias_module",
            Rc::new(move |vm, args| {
                let s = vm.check_string(args, 0)?;
                let raw = String::from_utf8_lossy(vm.bytes(Value::String(s)).unwrap_or_default())
                    .into_owned();
                if raw.len() <= 60 {
                    return vm.results(&[Value::String(s)]);
                }
                let normalized = raw.replace('.', "/");
                let alias = {
                    let mut rev = aliases_rev.borrow_mut();
                    if let Some(existing) = rev.get(&normalized) {
                        existing.clone()
                    } else {
                        let next_id = rev.len() + 1;
                        let alias = format!("__long_{next_id:04}");
                        rev.insert(normalized.clone(), alias.clone());
                        aliases_fwd.borrow_mut().insert(alias.clone(), normalized);
                        alias
                    }
                };
                let out = vm.new_string(alias.as_bytes())?;
                vm.results(&[out])
            }),
        )
        .map_err(|e| format!("register alias helper: {e}"))?;
    lua.set_global("__factorio_alias_module", alias_fn)
        .map_err(|e| format!("set global alias helper: {e}"))?;

    let mut total_fuel: u64 = 0;
    let mut peak_memory: usize = lua.memory();

    let mut run_chunk = |lua: &mut Lua, name: &str, src: &[u8]| -> Result<Vec<Value>, String> {
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let res = lua.exec(name, src).map_err(|e| format!("{name}: {e}"));
        let after = lua.tick_fuel_left();
        total_fuel = total_fuel.saturating_add(before.saturating_sub(after));
        peak_memory = peak_memory.max(lua.memory());
        res
    };

    run_chunk(
        &mut lua,
        "wrap_require",
        br#"
        local orig_require = require
        local alias_mod = __factorio_alias_module
        function require(name)
            return orig_require(alias_mod(name))
        end
        "#,
    )?;

    // 1. Load pinned `serpent.lua` (MIT) and expose global `serpent`.
    let serpent_src =
        std::fs::read(serpent_path).map_err(|e| format!("read {}: {e}", serpent_path.display()))?;
    let serpent_vals = run_chunk(&mut lua, "serpent.lua", &serpent_src)?;
    let serpent_val = serpent_vals.first().copied().unwrap_or(Value::Nil);
    lua.set_global("serpent", serpent_val)
        .map_err(|e| format!("set global serpent: {e}"))?;

    // 2. Install Factorio data-stage host globals (`defines`, `mods`, `feature_flags`, `table_size`, `log`).
    run_chunk(&mut lua, "factorio_prelude", FACTORIO_PRELUDE.as_bytes())?;
    run_chunk(
        &mut lua,
        "populate_defines_prototypes",
        POPULATE_PROTOTYPE_DEFINES.as_bytes(),
    )?;

    // 3. Run Factorio's data-stage files in exact official order.
    let stages: &[(&str, &str, bool)] = &[
        ("core", "core/lualib/dataloader.lua", true),
        ("core", "core/data.lua", true),
        ("base", "base/data.lua", true),
        ("base", "base/data-updates.lua", true),
        ("base", "base/data-final-fixes.lua", false),
    ];

    for &(mod_name, rel_path, required) in stages {
        let full = root.join(rel_path);
        if !full.is_file() {
            if required {
                return Err(format!("missing required stage file: {}", full.display()));
            }
            continue;
        }
        *current_mod.borrow_mut() = mod_name.to_owned();
        if rel_path != "core/lualib/dataloader.lua" {
            run_chunk(&mut lua, "clear_loaded", CLEAR_PACKAGE_LOADED.as_bytes())?;
        }
        let src = std::fs::read(&full).map_err(|e| format!("read {}: {e}", full.display()))?;
        let src = normalize_lua52_call_newlines(&src);
        files_loaded.borrow_mut().insert(rel_path.to_owned());
        run_chunk(&mut lua, rel_path, &src)?;
    }

    // 4. Inspect `data.raw` and compute both insertion-ordered and sorted canonical SHA-256 digests.
    let data_val = lua
        .global("data")
        .map_err(|e| format!("read global data: {e}"))?;
    let Value::Table(data_tbl) = data_val else {
        return Err("global `data` is not a table".to_owned());
    };
    let raw_val = lua
        .vm()
        .raw_get_field(data_tbl, b"raw")
        .map_err(|_| "read data.raw failed".to_owned())?;
    let Value::Table(raw_tbl) = raw_val else {
        return Err("`data.raw` is not a table".to_owned());
    };

    let (categories, prototypes) = count_data_raw(lua.vm(), raw_tbl)?;

    let mut raw_hasher = Sha256::new();
    let mut stack = Vec::new();
    hash_table_pairs(lua.vm(), raw_tbl, &mut stack, &mut raw_hasher)?;
    let raw_pairs_sha256 = raw_hasher.finalize_hex();

    // `base/data-updates.lua` appends barrel unlock effects by iterating `pairs(data.raw.fluid)`.
    // Under luagee's insertion-ordered `pairs()`, `raw_pairs_sha256` above captures the exact deterministic order.
    // For cross-interpreter `sorted_sha256` comparison against C LuaJIT (whose `pairs()` is hash-bucket ordered),
    // canonicalize that one `pairs()`-derived array before computing `sorted_sha256`.
    run_chunk(
        &mut lua,
        "canonicalize_fluid_effects",
        br#"
        local tech = data and data.raw and data.raw.technology and data.raw.technology["fluid-handling"]
        if tech and tech.effects then
            table.sort(tech.effects, function(a, b)
                if a.type ~= b.type then return tostring(a.type) < tostring(b.type) end
                return tostring(a.recipe) < tostring(b.recipe)
            end)
        end
        "#,
    )?;

    let mut sorted_sink = SortedSink::new(dump_sorted)?;
    stack.clear();
    hash_table_sorted(lua.vm(), raw_tbl, &mut stack, &mut sorted_sink)?;
    let sorted_sha256 = sorted_sink.finish()?;

    let final_memory = lua.memory();
    peak_memory = peak_memory.max(final_memory);

    Ok(RunSummary {
        raw_pairs_sha256,
        sorted_sha256,
        categories,
        prototypes,
        files_loaded: files_loaded.borrow().len(),
        stubs_synthesized: stubs_synthesized.borrow().len(),
        fuel_spent: total_fuel,
        peak_memory,
        final_memory,
        elapsed_ms: began.elapsed().as_millis(),
    })
}

fn count_data_raw(vm: &mut Vm, raw_tbl: TableId) -> Result<(usize, usize), String> {
    let mut categories = 0usize;
    let mut prototypes = 0usize;
    let mut key = Value::Nil;
    while let Some((k, v)) = vm.raw_next(raw_tbl, key).map_err(|_| "raw_next failed")? {
        categories += 1;
        if let Value::Table(cat_tbl) = v {
            let mut pkey = Value::Nil;
            while let Some((pk, _)) = vm.raw_next(cat_tbl, pkey).map_err(|_| "raw_next failed")? {
                prototypes += 1;
                pkey = pk;
            }
        }
        key = k;
    }
    Ok((categories, prototypes))
}

/// Canonical serialization in `pairs()` insertion order, hashing raw IEEE-754 binary64 bit patterns.
fn hash_table_pairs(
    vm: &mut Vm,
    tbl: TableId,
    ancestors: &mut Vec<TableId>,
    hasher: &mut Sha256,
) -> Result<(), String> {
    if let Some(pos) = ancestors.iter().position(|&t| t == tbl) {
        hasher.update(format!("C{pos};").as_bytes());
        return Ok(());
    }
    ancestors.push(tbl);
    hasher.update(b"T{");
    let mut key = Value::Nil;
    while let Some((k, v)) = vm.raw_next(tbl, key).map_err(|_| "raw_next failed")? {
        hash_value_pairs(vm, k, ancestors, hasher)?;
        hasher.update(b"=");
        hash_value_pairs(vm, v, ancestors, hasher)?;
        hasher.update(b",");
        key = k;
    }
    hasher.update(b"}");
    ancestors.pop();
    Ok(())
}

fn hash_value_pairs(
    vm: &mut Vm,
    val: Value,
    ancestors: &mut Vec<TableId>,
    hasher: &mut Sha256,
) -> Result<(), String> {
    match val {
        Value::Nil => hasher.update(b"N;"),
        Value::Boolean(b) => hasher.update(if b { b"B1;" } else { b"B0;" }),
        Value::Number(n) => {
            hasher.update(b"F");
            // Canonicalize NaN payload while keeping exact IEEE-754 bits (including -0.0) for all finite/inf values.
            let bits = if n.is_nan() {
                0x7ff8_0000_0000_0000u64
            } else {
                n.to_bits()
            };
            hasher.update(&bits.to_le_bytes());
            hasher.update(b";");
        }
        Value::String(_) => {
            let bytes = vm.bytes(val).unwrap_or_default();
            hasher.update(format!("S{}:", bytes.len()).as_bytes());
            hasher.update(bytes);
            hasher.update(b";");
        }
        Value::Table(t) => hash_table_pairs(vm, t, ancestors, hasher)?,
        Value::Function(_) => hasher.update(b"Fn;"),
        Value::Userdata(_) => hasher.update(b"Ud;"),
        Value::Thread(_) => hasher.update(b"Th;"),
        Value::Cell(_) => hasher.update(b"Cl;"),
    }
    Ok(())
}

struct SortedSink {
    hasher: Sha256,
    file: Option<std::io::BufWriter<std::fs::File>>,
}

impl SortedSink {
    fn new(path: Option<&Path>) -> Result<Self, String> {
        let file = match path {
            Some(p) => Some(std::io::BufWriter::new(
                std::fs::File::create(p).map_err(|e| format!("create {}: {e}", p.display()))?,
            )),
            None => None,
        };
        Ok(Self {
            hasher: Sha256::new(),
            file,
        })
    }

    fn update(&mut self, bytes: &[u8]) {
        self.hasher.update(bytes);
        if let Some(ref mut f) = self.file {
            use std::io::Write;
            let _ = f.write_all(bytes);
        }
    }

    fn finish(mut self) -> Result<String, String> {
        if let Some(ref mut f) = self.file {
            use std::io::Write;
            f.flush().map_err(|e| format!("flush sorted dump: {e}"))?;
        }
        Ok(self.hasher.finalize_hex())
    }
}

/// Canonical serialization with keys sorted lexicographically and `%.14g` normalized numbers,
/// matching `tools/suites/factorio_ref.lua` byte for byte for cross-interpreter verification.
fn hash_table_sorted(
    vm: &mut Vm,
    tbl: TableId,
    ancestors: &mut Vec<TableId>,
    hasher: &mut SortedSink,
) -> Result<(), String> {
    if let Some(pos) = ancestors.iter().position(|&t| t == tbl) {
        hasher.update(format!("C{pos};").as_bytes());
        return Ok(());
    }
    ancestors.push(tbl);
    let mut entries: Vec<(Vec<u8>, Value)> = Vec::new();
    let mut key = Value::Nil;
    while let Some((k, v)) = vm.raw_next(tbl, key).map_err(|_| "raw_next failed")? {
        let encoded_key = encode_sorted_key(vm, k);
        entries.push((encoded_key, v));
        key = k;
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    hasher.update(b"T{");
    for (ek, v) in entries {
        hasher.update(&ek);
        hasher.update(b"=");
        hash_value_sorted(vm, v, ancestors, hasher)?;
        hasher.update(b",");
    }
    hasher.update(b"}");
    ancestors.pop();
    Ok(())
}

fn encode_sorted_key(vm: &Vm, val: Value) -> Vec<u8> {
    match val {
        Value::Boolean(b) => if b { b"B1;" } else { b"B0;" }.to_vec(),
        Value::Number(n) => format!("D{};", format_canonical_number(n)).into_bytes(),
        Value::String(_) => {
            let bytes = vm.bytes(val).unwrap_or_default();
            let mut out = format!("S{}:", bytes.len()).into_bytes();
            out.extend_from_slice(bytes);
            out.push(b';');
            out
        }
        Value::Function(_) => b"Fn;".to_vec(),
        Value::Table(_) => b"Tb;".to_vec(),
        Value::Userdata(_) => b"Ud;".to_vec(),
        Value::Thread(_) => b"Th;".to_vec(),
        Value::Nil | Value::Cell(_) => b"N;".to_vec(),
    }
}

fn hash_value_sorted(
    vm: &mut Vm,
    val: Value,
    ancestors: &mut Vec<TableId>,
    hasher: &mut SortedSink,
) -> Result<(), String> {
    match val {
        Value::Nil => hasher.update(b"N;"),
        Value::Boolean(b) => hasher.update(if b { b"B1;" } else { b"B0;" }),
        Value::Number(n) => {
            let text = format_canonical_number(n);
            hasher.update(format!("D{text};").as_bytes());
        }
        Value::String(_) => {
            let bytes = vm.bytes(val).unwrap_or_default();
            hasher.update(format!("S{}:", bytes.len()).as_bytes());
            hasher.update(bytes);
            hasher.update(b";");
        }
        Value::Table(t) => hash_table_sorted(vm, t, ancestors, hasher)?,
        Value::Function(_) => hasher.update(b"Fn;"),
        Value::Userdata(_) => hasher.update(b"Ud;"),
        Value::Thread(_) => hasher.update(b"Th;"),
        Value::Cell(_) => hasher.update(b"Cl;"),
    }
    Ok(())
}

fn format_canonical_number(n: f64) -> String {
    if n == 0.0 {
        return "0".to_owned();
    }
    luagee::number::format(n)
}

fn print_summary(label: &str, s: &RunSummary) {
    println!(
        "{label}: raw_pairs_sha256={} sorted_sha256={} categories={} prototypes={} files={} stubs={} fuel={} peak_mem={} final_mem={} elapsed_ms={}",
        s.raw_pairs_sha256,
        s.sorted_sha256,
        s.categories,
        s.prototypes,
        s.files_loaded,
        s.stubs_synthesized,
        s.fuel_spent,
        s.peak_memory,
        s.final_memory,
        s.elapsed_ms,
    );
}

fn parse_hash_key(s: &str) -> Result<[u64; 2], String> {
    let (a, b) = s
        .split_once(',')
        .ok_or_else(|| format!("--hash-key expects H0,H1, got {s:?}"))?;
    let parse = |part: &str| -> Result<u64, String> {
        let p = part.trim();
        if let Some(hex) = p.strip_prefix("0x").or_else(|| p.strip_prefix("0X")) {
            u64::from_str_radix(hex, 16).map_err(|e| format!("bad hex u64 {p:?}: {e}"))
        } else {
            p.parse::<u64>().map_err(|e| format!("bad u64 {p:?}: {e}"))
        }
    };
    Ok([parse(a)?, parse(b)?])
}

fn parse_gc_stress(s: &str) -> Result<GcStress, String> {
    match s {
        "off" | "none" => Ok(GcStress::Off),
        "incremental" => Ok(GcStress::Incremental),
        "full" => Ok(GcStress::Full),
        other => Err(format!(
            "unknown --gc-stress mode {other:?} (expected off|incremental|full)"
        )),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut hash_key = DEFAULT_HASH_A;
    let mut gc_stress = GcStress::Off;
    let mut verify_all = false;
    let mut dump_sorted: Option<PathBuf> = None;
    let mut positional = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dump-sorted" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("factorio_suite: missing value for --dump-sorted");
                    return ExitCode::FAILURE;
                };
                dump_sorted = Some(PathBuf::from(val));
            }
            "--hash-key" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("factorio_suite: missing value for --hash-key");
                    return ExitCode::FAILURE;
                };
                match parse_hash_key(val) {
                    Ok(k) => hash_key = k,
                    Err(e) => {
                        eprintln!("factorio_suite: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            "--gc-stress" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("factorio_suite: missing value for --gc-stress");
                    return ExitCode::FAILURE;
                };
                match parse_gc_stress(val) {
                    Ok(mode) => gc_stress = mode,
                    Err(e) => {
                        eprintln!("factorio_suite: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            "--verify-all" => verify_all = true,
            arg if arg.starts_with("--") => {
                eprintln!("factorio_suite: unknown option {arg}");
                return ExitCode::FAILURE;
            }
            _ => positional.push(args[i].clone()),
        }
        i += 1;
    }

    if positional.len() != 2 {
        eprintln!(
            "usage: factorio_suite [--hash-key H0,H1] [--gc-stress off|incremental|full] [--verify-all] <factorio-data-dir> <serpent.lua>"
        );
        return ExitCode::FAILURE;
    }

    let root = Path::new(&positional[0]);
    let serpent = Path::new(&positional[1]);

    if !verify_all {
        match run_factorio(root, serpent, hash_key, gc_stress, dump_sorted.as_deref()) {
            Ok(summary) => {
                let tag = if cfg!(target_os = "wasi") {
                    "wasm32-wasip1"
                } else {
                    "native"
                };
                print_summary(tag, &summary);
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("factorio_suite: FAILED: {e}");
                return ExitCode::FAILURE;
            }
        }
    }

    let run_a = match run_factorio(
        root,
        serpent,
        DEFAULT_HASH_A,
        GcStress::Off,
        dump_sorted.as_deref(),
    ) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("factorio_suite: seed A failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    print_summary("native-seed-A", &run_a);

    let run_b = match run_factorio(root, serpent, DEFAULT_HASH_B, GcStress::Off, None) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("factorio_suite: seed B failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    print_summary("native-seed-B", &run_b);

    if run_a.raw_pairs_sha256 != run_b.raw_pairs_sha256 {
        eprintln!(
            "factorio_suite: HASH-KEY INDEPENDENCE FAILED: seed A {} != seed B {}",
            run_a.raw_pairs_sha256, run_b.raw_pairs_sha256
        );
        return ExitCode::FAILURE;
    }
    if run_a.fuel_spent != run_b.fuel_spent {
        eprintln!(
            "factorio_suite: FUEL INDEPENDENCE FAILED: seed A {} != seed B {}",
            run_a.fuel_spent, run_b.fuel_spent
        );
        return ExitCode::FAILURE;
    }

    let run_gc = match run_factorio(root, serpent, DEFAULT_HASH_A, GcStress::Incremental, None) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("factorio_suite: GcStress::Incremental failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    print_summary("native-gc-stress-inc", &run_gc);

    if run_a.raw_pairs_sha256 != run_gc.raw_pairs_sha256 {
        eprintln!(
            "factorio_suite: GC STRESS DETERMINISM FAILED: off {} != incremental {}",
            run_a.raw_pairs_sha256, run_gc.raw_pairs_sha256
        );
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

/// Pure-Rust FIPS 180-4 SHA-256 implementation (zero external crates).
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (&ki, &wi) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(ki)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        let pad_zeros = if self.buf_len <= 56 {
            56 - self.buf_len
        } else {
            120 - self.buf_len
        };
        let zeros = [0u8; 64];
        let mut left = pad_zeros;
        while left > 0 {
            let step = left.min(64);
            self.update(&zeros[..step]);
            left -= step;
        }
        self.update(&bit_len.to_be_bytes());

        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for word in self.state {
            for byte in word.to_be_bytes() {
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0f) as usize] as char);
            }
        }
        out
    }
}
