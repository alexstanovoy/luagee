//! The base library: `print`, `type`, `pcall`, `setfenv`, `require`, ... Source-only loading, no files.

use std::borrow::Cow;

use crate::heap::{Function, ResumableBuiltin};
use crate::value::{LocalHandle, SlotKind, SlotVal};
use crate::vm::{Args, EnvTarget, LuaError, Vm};
use crate::{Limit, ModuleName};
use luagee_core::base::{
    self as core_base, GcOption, SourcePrecheckError, check_tonumber_base, format_cannot_open,
    format_error_loading_module, format_loader_miss, format_module_conflict,
    format_module_not_found, format_module_not_found_header, format_no_preload,
    format_require_loop, gc_count_kb, gcinfo_kb, module_package_prefix, module_path,
    parse_env_level, parse_gc_option, precheck_source, select_skip,
};
use luagee_core::fuel;
use luagee_core::number::parse_in_base;
use luagee_core::{chunk_id, module_name};

/// The most values a library function returns or unpacks at once (Lua 5.1's C stack limit).
pub(crate) const MAX_RESULTS: usize = core_base::MAX_RESULTS;

fn register_base_functions(vm: &mut Vm, globals: LocalHandle) -> Result<(), LuaError> {
    for (name, f) in [
        ("assert", assert as super::Native),
        ("collectgarbage", collectgarbage),
        ("dofile", dofile),
        ("error", error),
        ("gcinfo", gcinfo),
        ("getfenv", getfenv),
        ("getmetatable", getmetatable),
        ("load", load),
        ("loadfile", loadfile),
        ("loadstring", load),
        ("newproxy", newproxy),
        ("print", print),
        ("rawequal", rawequal),
        ("rawget", rawget),
        ("rawset", rawset),
        ("select", select),
        ("setfenv", setfenv),
        ("setmetatable", setmetatable),
        ("tonumber", tonumber),
        ("type", type_),
        ("unpack", unpack),
    ] {
        vm.register(globals, name, f)?;
    }
    for (name, builtin) in [
        ("pcall", ResumableBuiltin::Pcall),
        ("tostring", ResumableBuiltin::Tostring),
        ("xpcall", ResumableBuiltin::Xpcall),
    ] {
        vm.register_resumable(globals, name, builtin)?;
    }
    let next_fn = vm.native("next", next, Vec::new())?;
    if let Some(id) = next_fn.as_function() {
        vm.next_fn = Some(id);
    }
    vm.set_field(globals, "next", next_fn)?;
    let pairs_fn = vm.native("pairs", pairs, vec![next_fn])?;
    vm.set_field(globals, "pairs", pairs_fn)?;
    let step = vm.native("ipairs_aux", ipairs_step, Vec::new())?;
    if let Some(id) = step.as_function() {
        vm.ipairs_fn = Some(id);
    }
    let ipairs = vm.native("ipairs", ipairs, vec![step])?;
    vm.set_field(globals, "ipairs", ipairs)?;
    vm.set_field(globals, "_G", SlotVal::table(globals))?;
    let version = vm.new_string_slot(core_base::LUA_VERSION)?;
    vm.set_field(globals, "_VERSION", version)?;
    Ok(())
}

pub(super) fn open(vm: &mut Vm) -> Result<(), LuaError> {
    let globals = vm.globals;
    register_base_functions(vm, globals)?;
    vm.register(globals, "module", module)?;
    let _package = init_package(vm)?;
    vm.set_field(vm.loaded, "_G", SlotVal::table(globals))?;
    Ok(())
}

/// Opens the base globals (without `package`, `module`, `require`) for selective C-API loading.
pub(super) fn open_base_only(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    let globals = vm.globals;
    register_base_functions(vm, globals)?;
    vm.set_field(vm.loaded, "_G", SlotVal::table(globals))?;
    Ok(globals)
}

/// Opens `package`, `module`, and `require` for selective C-API loading.
pub(super) fn open_package_only(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    let globals = vm.globals;
    vm.register(globals, "module", module)?;
    let package = init_package(vm)?;
    // If `table` or `string` was opened before `package`, wire up their lazy preload modules now.
    if let Some(table_lib) = vm.get_field(vm.loaded, "table")?.as_table() {
        super::table::register_preloads(vm, table_lib)?;
    }
    if vm.get_field(vm.loaded, "string")?.is_table() {
        super::buffer::register_preload(vm)?;
    }
    Ok(package)
}

/// Builds the `package` table (`loaded`, `preload`, `loaders`, `seeall`), binds `require` to it, and caches it.
fn init_package(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    let globals = vm.globals;
    let package = vm.allocate_table(0, 4)?;
    vm.set_field(package, "loaded", SlotVal::table(vm.loaded))?;
    let preload = vm.allocate_table(0, 0)?;
    vm.set_field(package, "preload", SlotVal::table(preload))?;
    let loaders = vm.allocate_table(2, 0)?;
    let preload_loader = vm.native(
        "loader_preload",
        loader_preload,
        vec![SlotVal::table(package)],
    )?;
    let host_loader = vm.native("loader_host", loader_host, Vec::new())?;
    vm.raw_set_checked(loaders, SlotVal::number(1.0), preload_loader)?;
    vm.raw_set_checked(loaders, SlotVal::number(2.0), host_loader)?;
    vm.set_field(package, "loaders", SlotVal::table(loaders))?;
    vm.register(package, "seeall", seeall)?;
    vm.set_field(globals, "package", SlotVal::table(package))?;
    // require reads package.loaders from upvalue 0 and marks in-progress loads with private upvalue 1.
    let sentinel = vm.native("require_sentinel", require_sentinel, Vec::new())?;
    let require = vm.native("require", require, vec![SlotVal::table(package), sentinel])?;
    vm.set_field(globals, "require", require)?;
    vm.set_field(vm.loaded, "package", SlotVal::table(package))?;
    Ok(package)
}

fn assert(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let value = vm.check_any_slot(args, 0)?;
    if value.is_truthy() {
        return vm.return_top(args.count);
    }
    let arg1 = vm.arg_slot(args, 1);
    let error = match arg1.decode() {
        // A string is raised as it is (its position added where a Lua caller locates it): no copy.
        SlotKind::String(s) => LuaError::runtime(
            vm.to_value(SlotVal::string(s)),
            crate::vm::Traceback::default(),
            false,
        ),
        // A number message is raised as its text, with a position, as LuaJIT does.
        SlotKind::Number(n) => {
            let text = vm.format_number(n)?;
            vm.error(text.into_bytes())
        }
        SlotKind::Nil if args.count < 2 => vm.error(core_base::ERR_ASSERTION_FAILED),
        // Any other message is raised as it is, as LuaJIT does.
        _ => {
            return Err(LuaError::runtime(vm.to_value(arg1), vm.traceback(), true));
        }
    };
    Err(if vm.call_site.is_from_lua() {
        error
    } else {
        vm.locate_nowhere(error)
    })
}

/// Zero-sized marker payload for empty userdata created by `newproxy`.
struct Proxy;

/// Private unforgeable sentinel stored in `package.loaded[name]` while `require(name)` is running.
fn require_sentinel(_vm: &mut Vm, _args: Args) -> Result<usize, LuaError> {
    Ok(0)
}

fn newproxy(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.check_args(args)?;
    vm.charge_fuel(fuel::USERDATA_COST)?;
    let arg0 = vm.arg_slot(args, 0);
    let metatable = match arg0.decode() {
        SlotKind::Nil | SlotKind::Boolean(false) => None,
        SlotKind::Boolean(true) => {
            let mt = vm.allocate_table_priced(0, 0, fuel::TABLE_COST)?;
            vm.heap.tables.get_mut(mt).proxy_meta = true;
            Some(mt)
        }
        _ => {
            let valid = vm
                .metatable(arg0)
                .filter(|&mt| vm.heap.table(mt).proxy_meta);
            match valid {
                Some(mt) => Some(mt),
                None => return Err(vm.arg_error(args, 0, core_base::ERR_BAD_PROXY)),
            }
        }
    };
    let root = metatable.map_or(SlotVal::NIL, SlotVal::table);
    let ud = vm.retry_oom_rooted(root, |vm| {
        vm.heap.new_userdata_charged(Box::new(Proxy), metatable, 0)
    })?;
    vm.results_slots(&[SlotVal::userdata(ud)])
}

fn collectgarbage(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    // Shared, not copied: an invalid option can be a string of any length.
    let option = vm.opt_string_arc(args, 0)?;
    match parse_gc_option(option.as_deref()) {
        Ok(GcOption::Collect) => {
            vm.collect_explicit()?;
            vm.results_slots(&[SlotVal::ZERO])
        }
        Ok(GcOption::Step) => {
            vm.collect_explicit()?;
            vm.results_slots(&[SlotVal::TRUE])
        }
        Ok(GcOption::Count) => {
            vm.results_slots(&[SlotVal::number(gc_count_kb(vm.heap.total_memory() as i64))])
        }
        // The collector runs by the interpreter's own accounting; scripts cannot stop or tune it.
        Ok(GcOption::NoOpZero) => vm.results_slots(&[SlotVal::ZERO]),
        Ok(GcOption::NoOpTuning) => vm.results_slots(&[SlotVal::number(200.0)]),
        Err(message) => Err(vm.arg_error(args, 0, &message)),
    }
}

fn gcinfo(vm: &mut Vm, _args: Args) -> Result<usize, LuaError> {
    vm.results_slots(&[SlotVal::number(
        gcinfo_kb(vm.heap.total_memory() as i64) as f64
    )])
}

fn error(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let value = vm.arg_slot(args, 0);
    let level = vm.opt_integer(args, 1, 1)?;
    vm.charge_fuel(fuel::ERROR_COST)?;
    let value = vm.prefix_error_value(value, level)?;
    Err(LuaError::runtime(vm.to_value(value), vm.traceback(), true))
}

/// Resolves a numeric `getfenv`/`setfenv` stack level (0: running thread env, 1: direct caller).
fn level_target(vm: &mut Vm, args: Args, level: usize) -> Result<EnvTarget, LuaError> {
    if level == 0 {
        return Ok(EnvTarget::Thread);
    }
    vm.env_target_at_level(level)
        .ok_or_else(|| vm.arg_error(args, 0, core_base::ERR_INVALID_LEVEL))
}

fn target_env(vm: &mut Vm, args: Args, allow_nil: bool) -> Result<EnvTarget, LuaError> {
    let arg0 = vm.arg_slot(args, 0);
    if let Some(f) = arg0.as_function() {
        return match vm.heap.functions.get(f) {
            Function::Lua { .. } => Ok(EnvTarget::LuaFunc(f)),
            Function::Native { .. } => Ok(EnvTarget::Native),
        };
    }
    if allow_nil && arg0.is_nil() {
        return level_target(vm, args, 1);
    }
    let n = vm.check_number(args, 0)?;
    let level = parse_env_level(n).map_err(|msg| vm.arg_error(args, 0, msg))?;
    level_target(vm, args, level)
}

fn getfenv(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let env = match target_env(vm, args, true)? {
        EnvTarget::LuaFunc(f) => match vm.heap.functions.get(f) {
            Function::Lua { env, .. } => *env,
            Function::Native { .. } => unreachable!("EnvTarget::LuaFunc is a Lua function"),
        },
        EnvTarget::Thread | EnvTarget::Native => vm.thread_env(vm.current),
    };
    vm.results_slots(&[SlotVal::table(env)])
}

fn setfenv(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 1)?;
    match target_env(vm, args, false)? {
        EnvTarget::Thread => {
            vm.set_thread_env(vm.current, table);
            Ok(0)
        }
        EnvTarget::LuaFunc(f) => {
            if !vm.set_function_env(f, table) {
                return Err(vm.error(core_base::ERR_SETFENV_CANNOT));
            }
            vm.results_slots(&[SlotVal::function(f)])
        }
        EnvTarget::Native => Err(vm.error(core_base::ERR_SETFENV_CANNOT)),
    }
}

fn getmetatable(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let value = vm.check_any_slot(args, 0)?;
    let Some(mt) = vm.metatable(value) else {
        return vm.results_slots(&[SlotVal::NIL]);
    };
    let protected = vm.heap.raw_get(mt, SlotVal::string(vm.names.metatable));
    if !protected.is_nil() {
        return vm.results_slots(&[protected]);
    }
    vm.results_slots(&[SlotVal::table(mt)])
}

fn setmetatable(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let arg1 = vm.arg_slot(args, 1);
    let metatable = if arg1.is_nil() && args.count >= 2 {
        None
    } else if let Some(mt) = arg1.as_table() {
        Some(mt)
    } else {
        return Err(vm.arg_error(args, 1, core_base::ERR_NIL_OR_TABLE));
    };
    if let Some(current) = vm.heap.table(table).metatable {
        if !vm
            .heap
            .raw_get(current, SlotVal::string(vm.names.metatable))
            .is_nil()
        {
            return Err(vm.error(core_base::ERR_PROTECTED_METATABLE));
        }
    }
    vm.heap.set_metatable(table, metatable);
    vm.results_slots(&[SlotVal::table(table)])
}

fn ipairs_step(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let Some(i) = vm.check_integer(args, 1)?.checked_add(1) else {
        return vm.results_slots(&[SlotVal::NIL]);
    };
    let value = vm.heap.tables.get(table).get_int(i, &vm.heap.hasher);
    if value.is_nil() {
        return vm.results_slots(&[SlotVal::NIL]);
    }
    vm.results_slots(&[SlotVal::number(i as f64), value])
}

fn ipairs(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.check_any_slot(args, 0)?;
    let table = vm.check_table_local(args, 0)?;
    // The same iterator every time, as LuaJIT gives it.
    let step = vm.native_upvalue(args, 0);
    vm.results_slots(&[step, SlotVal::table(table), SlotVal::ZERO])
}

fn next(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let key = vm.arg_slot(args, 1);
    match vm.table_next(table, key, true)? {
        Some((k, v)) => vm.results_slots(&[k, v]),
        None => vm.results_slots(&[SlotVal::NIL]),
    }
}

fn pairs(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    // LuaJIT asks for any value first, then for a table, and always returns the builtin `next` captured at init.
    vm.check_any_slot(args, 0)?;
    let table = vm.check_table_local(args, 0)?;
    let next_value = vm.native_upvalue(args, 0);
    vm.results_slots(&[next_value, SlotVal::table(table), SlotVal::NIL])
}

fn print(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.with_buf(|vm, line| {
        for i in 0..args.count {
            if i > 0 {
                line.push(vm, b'\t')?;
            }
            let shown = vm.display_value(vm.stack[args.base + i])?;
            vm.charge_fuel(1)?;
            if !line.extend_value(vm, shown)? {
                return Err(vm.error(core_base::ERR_PRINT_TOSTRING));
            }
        }
        let mut bytes = line.take_bytes();
        bytes.push(b'\n');
        if let Some(sink) = vm.print.as_mut() {
            sink(&bytes);
        }
        Ok(0)
    })
}

fn rawequal(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let a = vm.check_any_slot(args, 0)?;
    let b = vm.check_any_slot(args, 1)?;
    let eq = vm.raw_equal_metered(a, b)?;
    vm.results_slots(&[SlotVal::boolean(eq)])
}

fn rawget(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let key = vm.check_any_slot(args, 1)?;
    let value = vm.heap.raw_get(table, key);
    if value.is_nil() {
        vm.report_missing(vm.missing_namespace(table), key);
    }
    vm.results_slots(&[value])
}

fn rawset(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let key = vm.check_any_slot(args, 1)?;
    let value = vm.check_any_slot(args, 2)?;
    vm.raw_set_checked(table, key, value)?;
    vm.results_slots(&[SlotVal::table(table)])
}

fn select(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let rest = args.count.saturating_sub(1);
    if let Some(s) = vm.arg_slot(args, 0).as_string() {
        if vm.heap.string(s).first() == Some(&b'#') {
            return vm.results_slots(&[SlotVal::number(rest as f64)]);
        }
    }
    let n = i64::from(crate::number::to_int32_indefinite(
        vm.check_number(args, 0)?,
    ));
    let skipped = select_skip(n, rest).map_err(|msg| vm.arg_error(args, 0, msg))?;
    let kept = rest - skipped;
    let cost = fuel::select_results(kept);
    if cost > 0 {
        vm.charge_fuel(cost)?;
    }
    vm.return_top(kept)
}

fn tonumber(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let value = vm.check_any_slot(args, 0)?;
    let base = vm.opt_integer(args, 1, 10)?;
    if base == 10 {
        let n = vm
            .coerce_number(value)?
            .map_or(SlotVal::NIL, SlotVal::canonical_number);
        return vm.results_slots(&[n]);
    }
    // LuaJIT asks for the string before it checks the base.
    let s = vm.check_string_local(args, 0)?;
    let radix = check_tonumber_base(base).map_err(|msg| vm.arg_error(args, 1, msg))?;
    vm.charge_fuel(fuel::base_tonumber_base(vm.heap.string(s).len()))?;
    let text = vm.heap.string(s);
    let result = parse_in_base(text, radix).map_or(SlotVal::NIL, SlotVal::canonical_number);
    vm.results_slots(&[result])
}

fn type_(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let value = vm.check_any_slot(args, 0)?;
    vm.push_string(value.type_name().as_bytes())
}

fn unpack(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let first = vm.opt_integer(args, 1, 1)?;
    let last = if vm.arg_slot(args, 2).is_nil() {
        vm.heap.table(table).border() as i64
    } else {
        vm.check_integer(args, 2)?
    };
    let count =
        luagee_core::table::plan_unpack(first, last, MAX_RESULTS).map_err(|msg| vm.error(msg))?;
    if count == 0 {
        return Ok(0);
    }
    vm.charge_fuel(fuel::table_unpack(count))?;
    for i in first..=last {
        let value = vm.heap.tables.get(table).get_int(i, &vm.heap.hasher);
        vm.push(value)?;
    }
    Ok(count)
}

// --- loading -------------------------------------------------------------------------------------------------

/// Compiles source into a function in the thread's globals, counting it against the source limits. Ok(Err(message))
/// for source that does not compile. `name` is the chunk's name as given (what `debug.getinfo` reports as its
/// source), `chunk` that name as positions print it.
/// Compiles a chunk; `prepaid` of its price (a fuel a 4 bytes) was paid while its pieces were read.
pub(crate) fn compile(
    vm: &mut Vm,
    source: &[u8],
    name: LocalHandle,
    chunk: &str,
    prepaid: u64,
) -> Result<Result<SlotVal, (u32, String)>, LuaError> {
    let scripts_loaded = match precheck_source(
        source,
        chunk,
        &vm.limits,
        vm.scripts_loaded,
        vm.modules_loaded,
    ) {
        Ok(next) => next,
        Err(SourcePrecheckError::Bytecode(msg)) => return Ok(Err((0, msg))),
        Err(SourcePrecheckError::Limit(limit)) => return Err(LuaError::Limit(limit)),
    };
    vm.scripts_loaded = scripts_loaded;
    vm.modules_loaded += 1;
    vm.charge_fuel(fuel::base_load_source(source.len()).saturating_sub(prepaid))?;
    crate::lua::compile_chunk(vm, source, name, chunk)
}

fn loaded_result(vm: &mut Vm, compiled: Result<SlotVal, (u32, String)>) -> Result<usize, LuaError> {
    match compiled {
        Ok(function) => vm.results_slots(&[function]),
        Err((_, message)) => {
            let message = vm.intern_string_value(message.as_bytes())?;
            vm.results_slots(&[SlotVal::NIL, message])
        }
    }
}

/// Reads a source chunk from a Lua reader function into `source`, charging fuel and transient capacity as pieces arrive.
/// Returns `Ok(Some(err_val))` when the reader raised a Lua error or returned an invalid chunk type.
#[inline(never)]
fn read_from_reader(
    vm: &mut Vm,
    chunk: SlotVal,
    source: &mut Vec<u8>,
    reserved: &mut usize,
    prepaid: &mut u64,
) -> Result<Option<SlotVal>, LuaError> {
    enum ReaderPiece {
        String(LocalHandle),
        Int([u8; 24], usize),
        Float(String),
    }
    let mut uncharged = 0usize;
    loop {
        vm.charge_fuel(1)?;
        // An error in the reader is load's failure, as in LuaJIT: nil and the error.
        let piece = match vm.protect(|vm| vm.call_meta(chunk, &[]))? {
            Ok(piece) => piece,
            Err(error) => return Ok(Some(error)),
        };
        let (piece_data, piece_len) = match piece.decode() {
            SlotKind::Nil => break,
            SlotKind::String(s) => {
                let len = vm.heap.string(s).len();
                if len == 0 {
                    break;
                }
                (ReaderPiece::String(s), len)
            }
            SlotKind::Number(n) => {
                let mut tmp = [0u8; 24];
                if let Some(bytes) = crate::number::format_int_bytes(n, &mut tmp) {
                    let len = bytes.len();
                    let mut out = [0u8; 24];
                    out[..len].copy_from_slice(bytes);
                    (ReaderPiece::Int(out, len), len)
                } else {
                    let text = vm.format_number(n)?;
                    let len = text.len();
                    (ReaderPiece::Float(text), len)
                }
            }
            _ => {
                let mut message = vm.where_(1);
                message.extend_from_slice(core_base::ERR_READER_MUST_RETURN_STRING.as_bytes());
                let message = vm.intern_string_value(&message)?;
                return Ok(Some(message));
            }
        };
        let needed = source.len().saturating_add(piece_len);
        if needed > vm.limits.module_size {
            return Err(LuaError::Limit(Limit::ModuleSize));
        }
        // A piece is paid at the compile price before it is copied: a reader that then fails has
        // paid for what it read, and the compile charges only the rest.
        let acc = uncharged.saturating_add(piece_len);
        let price = fuel::base_load_source(acc);
        crate::work::visit(crate::work::Work::Bytes, piece_len);
        if price > 0 {
            vm.charge_fuel(price)?;
            *prepaid = prepaid.saturating_add(price);
        }
        uncharged = acc % fuel::SOURCE_BYTES_PER_FUEL;
        if needed > source.capacity() {
            let new_cap = needed
                .max(source.capacity().saturating_mul(2))
                .max(64)
                .min(vm.limits.module_size);
            let growth = new_cap - source.capacity();
            let piece_root = match piece_data {
                ReaderPiece::String(s) => SlotVal::string(s),
                _ => SlotVal::NIL,
            };
            let mut vm = vm.oom_root_guard(&[piece_root]);
            vm.add_transient(growth)?;
            *reserved = reserved.saturating_add(growth);
            source.reserve_exact(new_cap - source.len());
        }
        match piece_data {
            ReaderPiece::String(s) => source.extend_from_slice(vm.heap.string(s)),
            ReaderPiece::Int(buf, len) => source.extend_from_slice(&buf[..len]),
            ReaderPiece::Float(text) => source.extend_from_slice(text.as_bytes()),
        }
    }
    Ok(None)
}

fn load(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let chunk = vm.arg_slot(args, 0);
    let given = vm.opt_string_local(args, 1)?;
    let mut vm = vm.root_guard();
    if let Some(name) = given {
        vm.push_root(SlotVal::string(name))?;
    }
    let mut prepaid = 0u64;
    // A string is shared, not copied; a reader's pieces are read into `read`, whose capacity is reserved as transient.
    let mut read = Vec::new();
    let mut reserved = 0usize;
    let load_result = (|| -> Result<usize, LuaError> {
        let (shared, source_name) = if chunk.is_string() || chunk.is_number() {
            let text = vm.check_string_local(args, 0)?;
            (Some(vm.heap.string_arc(text)), Some(text))
        } else if chunk.is_function() {
            if let Some(error) =
                read_from_reader(&mut vm, chunk, &mut read, &mut reserved, &mut prepaid)?
            {
                return vm.results_slots(&[SlotVal::NIL, error]);
            }
            (None, None)
        } else {
            return Err(vm.arg_type_error(args, 0, "function"));
        };
        let source = shared.as_deref().unwrap_or(&read);
        // Without a name, a string chunk is named by its source, as in Lua, and a reader's chunk is "=(load)".
        let name = match (given, source_name) {
            (Some(name), _) | (None, Some(name)) => name,
            (None, None) => {
                let id = vm.intern_bytes(b"=(load)")?;
                vm.push_root(SlotVal::string(id))?;
                id
            }
        };
        let shown = chunk_id(vm.heap.string(name));
        let compiled = compile(&mut vm, source, name, &shown, prepaid)?;
        loaded_result(&mut vm, compiled)
    })();
    drop(read);
    vm.heap.release_transient(reserved);
    load_result
}

/// Validates `name` as a [`ModuleName`] and reads its source through the host's loader.
/// Returns `Err(reason)` on invalid name or missing module without raising a Lua error.
fn read_module_source(vm: &mut Vm, name: &[u8]) -> Result<Cow<'static, [u8]>, String> {
    let module = module_name(name)?;
    match vm
        .loader
        .as_mut()
        .and_then(|loader| loader.load_source(&module))
    {
        Some(source) => Ok(luagee_core::loader::module_source_bytes(source)),
        None => Err(format_module_not_found(name)),
    }
}

/// Reads a module through the host's loader, raising a Lua error on invalid name or missing module.
fn read_module(vm: &mut Vm, name: &[u8]) -> Result<Cow<'static, [u8]>, LuaError> {
    read_module_source(vm, name).map_err(|message| vm.error(message))
}

#[allow(
    clippy::ptr_arg,
    reason = "the owned buffer's capacity is charged during compilation"
)]
fn owned_source_capacity(source: &Cow<'_, [u8]>) -> usize {
    match source {
        Cow::Owned(bytes) => bytes.capacity(),
        Cow::Borrowed(_) => 0,
    }
}

fn run_module(vm: &mut Vm, name: &[u8], arg: Option<SlotVal>) -> Result<usize, LuaError> {
    let function = {
        let source = read_module(vm, name)?;
        let source_bytes = owned_source_capacity(&source);
        vm.with_transient(source_bytes, |vm| {
            let raw = std::str::from_utf8(name).expect("read_module validated UTF-8");
            let chunk = format!("@{raw}");
            if chunk.len() > vm.limits.string_length {
                return Err(vm.string_overflow());
            }
            let source_name = vm.intern_bytes(chunk.as_bytes())?;
            let mut vm = vm.root_guard();
            vm.push_root(SlotVal::string(source_name))?;
            match compile(
                &mut vm,
                &source,
                source_name,
                &chunk_id(chunk.as_bytes()),
                0,
            )? {
                Ok(function) => Ok(function),
                Err((_, message)) => Err(vm.error(format_error_loading_module(name, &message))),
            }
        })?
    };
    let slot = vm.stack.len();
    let count = usize::from(arg.is_some());
    vm.reserve_stack_rooted(slot + 1 + count, &[function, arg.unwrap_or(SlotVal::NIL)])?;
    vm.stack.push(function);
    if let Some(value) = arg {
        vm.stack.push(value);
    }
    vm.call_value(slot, count)
}

/// A module name argument, refused at once when it is too long to be one (so no work scales with a huge string).
fn module_argument(vm: &mut Vm, args: Args) -> Result<LocalHandle, LuaError> {
    let name = vm.check_string_local(args, 0)?;
    let length = vm.heap.string(name).len();
    vm.charge_fuel(fuel::base_module_name(length))?;
    if length > ModuleName::MAX_LENGTH
        && let Err(message) = module_name(vm.heap.string(name))
    {
        return Err(vm.error(message));
    }
    Ok(name)
}

fn loadfile(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let Some(name) = vm.opt_string_local(args, 0)? else {
        let message = vm.intern_string_value(core_base::ERR_NO_STDIN.as_bytes())?;
        return vm.results_slots(&[SlotVal::NIL, message]);
    };
    let name_bytes = vm.heap.string_arc(name);
    vm.charge_fuel(fuel::base_module_name(name_bytes.len()))?;
    let source = match read_module_source(vm, &name_bytes) {
        Ok(source) => source,
        Err(reason) => {
            let message = format_cannot_open(&name_bytes, &reason);
            let message = vm.intern_string_value(message.as_bytes())?;
            return vm.results_slots(&[SlotVal::NIL, message]);
        }
    };
    let raw = std::str::from_utf8(&name_bytes).expect("read_module_source validated UTF-8");
    let chunk = format!("@{raw}");
    if chunk.len() > vm.limits.string_length {
        return Err(vm.string_overflow());
    }
    let source_bytes = owned_source_capacity(&source);
    let compiled = vm.with_transient(source_bytes, |vm| {
        let source_name = vm.intern_bytes(chunk.as_bytes())?;
        let mut vm = vm.root_guard();
        vm.push_root(SlotVal::string(source_name))?;
        compile(
            &mut vm,
            &source,
            source_name,
            &chunk_id(chunk.as_bytes()),
            0,
        )
    })?;
    drop(source);
    loaded_result(vm, compiled)
}

fn dofile(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let name = module_argument(vm, args)?;
    let name = vm.heap.string_arc(name);
    let slot = vm.stack.len();
    let produced = run_module(vm, &name, None)?;
    vm.stack.truncate(slot + produced);
    vm.return_top(produced)
}

/// `package.loaders[1]`: looks up `package.preload[name]`, returning it or a diagnostic string.
fn loader_preload(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let name = vm.check_string_local(args, 0)?;
    vm.charge_fuel(fuel::base_module_name(vm.heap.string(name).len()))?;
    let Some(package) = vm.native_upvalue(args, 0).as_table() else {
        unreachable!("loader_preload is made with the package table")
    };
    let Some(preload) = vm.get_field(package, "preload")?.as_table() else {
        return Err(vm.error(core_base::ERR_PRELOAD_MUST_BE_TABLE));
    };
    let loader = vm.heap.raw_get(preload, SlotVal::string(name));
    if loader.is_nil() {
        let message = format_no_preload(vm.heap.string(name));
        vm.push_string(message.as_bytes())
    } else {
        vm.results_slots(&[loader])
    }
}

/// `package.loaders[2]`: loads a module through the host's configured [`crate::Loader`], respecting [`ModuleName`]
/// confinement and source-only limits.
fn loader_host(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let name = vm.check_string_local(args, 0)?;
    let name_bytes = vm.heap.string_arc(name);
    vm.charge_fuel(fuel::base_module_name(name_bytes.len()))?;
    if name_bytes.len() > ModuleName::MAX_LENGTH
        && let Err(message) = module_name(&name_bytes)
    {
        return vm.push_string(format!("\n\t{message}").as_bytes());
    }
    let path = module_path(&name_bytes);
    let source = match read_module_source(vm, &path) {
        Ok(source) => source,
        Err(reason) => {
            let message = format_loader_miss(&path, &reason);
            return vm.push_string(message.as_bytes());
        }
    };
    let raw = std::str::from_utf8(&path).expect("read_module_source validated UTF-8");
    let chunk = format!("@{raw}");
    if chunk.len() > vm.limits.string_length {
        return Err(vm.string_overflow());
    }
    let source_bytes = owned_source_capacity(&source);
    let compiled = vm.with_transient(source_bytes, |vm| {
        let source_name = vm.intern_bytes(chunk.as_bytes())?;
        let mut vm = vm.root_guard();
        vm.push_root(SlotVal::string(source_name))?;
        compile(
            &mut vm,
            &source,
            source_name,
            &chunk_id(chunk.as_bytes()),
            0,
        )
    })?;
    drop(source);
    match compiled {
        Ok(function) => vm.results_slots(&[function]),
        Err((_, message)) => Err(vm.error(format_error_loading_module(&name_bytes, &message))),
    }
}

fn require(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let name = vm.check_string_local(args, 0)?;
    vm.charge_fuel(fuel::base_module_name(vm.heap.string(name).len()))?;
    let Some(package) = vm.native_upvalue(args, 0).as_table() else {
        unreachable!("require is made with the package table")
    };
    let sentinel = vm.native_upvalue(args, 1);
    let mut vm = vm.root_guard();
    vm.push_root(SlotVal::string(name))?;
    let loaded = vm.heap.raw_get(vm.loaded, SlotVal::string(name));
    if loaded.is_truthy() {
        if loaded == sentinel {
            let msg = format_require_loop(vm.heap.string(name));
            return Err(vm.error(msg));
        }
        return vm.results_slots(&[loaded]);
    }
    let Some(loaders) = vm.get_field(package, "loaders")?.as_table() else {
        return Err(vm.error(core_base::ERR_LOADERS_MUST_BE_TABLE));
    };
    vm.push_root(SlotVal::table(loaders))?;
    let mut found = SlotVal::NIL;
    let not_found = vm.with_buf(|vm, detail| {
        let mut index = 1i64;
        loop {
            vm.charge_fuel(1)?;
            let searcher = vm.heap.tables.get(loaders).get_int(index, &vm.heap.hasher);
            if searcher.is_nil() {
                let prefix = format_module_not_found_header(vm.heap.string(name));
                let prefix_len = prefix.len();
                let mut message = detail.take_bytes();
                let total = prefix_len.saturating_add(message.len());
                vm.charge_fuel(fuel::copy_bytes(total))?;
                crate::work::visit(crate::work::Work::Bytes, total);
                vm.add_transient(prefix_len)?;
                message.splice(0..0, prefix.into_bytes());
                let err = vm.error(message);
                vm.heap.release_transient(prefix_len);
                return Ok(Some(err));
            }
            let result = vm.call_meta(searcher, &[SlotVal::string(name)])?;
            if result.is_function() {
                found = result;
                return Ok(None);
            } else if result.is_string() || result.is_number() {
                let _ = detail.extend_value(vm, result)?;
            }
            index = index.saturating_add(1);
        }
    })?;
    if let Some(err) = not_found {
        return Err(err);
    }
    vm.push_root(found)?;
    // While a module runs, its entry is a private unforgeable sentinel, so a cycle is an error.
    let loaded_table = vm.loaded;
    vm.raw_set_checked(loaded_table, SlotVal::string(name), sentinel)?;
    let result = match vm.call_meta(found, &[SlotVal::string(name)]) {
        Ok(result) => result,
        Err(e) => {
            let loaded_table = vm.loaded;
            vm.heap.clear_existing(loaded_table, SlotVal::string(name));
            return Err(e);
        }
    };
    let loaded_table = vm.loaded;
    let current = vm.heap.raw_get(loaded_table, SlotVal::string(name));
    let value = if !result.is_nil() {
        result
    } else if current != sentinel {
        current
    } else {
        SlotVal::TRUE
    };
    if let Err(error) = vm.raw_set_checked(loaded_table, SlotVal::string(name), value) {
        vm.heap.clear_existing(loaded_table, SlotVal::string(name));
        return Err(error);
    }
    vm.results_slots(&[value])
}

fn module(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let name = vm.check_string_local(args, 0)?;
    vm.charge_fuel(fuel::base_module_name(vm.heap.string(name).len()))?;
    let name_bytes = vm.heap.string_arc(name);
    let existing = vm.heap.raw_get(vm.loaded, SlotVal::string(name));
    let table = if let Some(t) = existing.as_table() {
        // Any non-table entry (including require's private sentinel) is replaced by the module table.
        t
    } else {
        // Find or make the nested tables of `a.b.c` in the current thread's globals.
        let mut table = vm.thread_env(vm.current);
        for part in name_bytes.split(|&c| c == b'.') {
            let key = {
                let mut vm = vm.oom_root_guard(&[SlotVal::table(table)]);
                vm.intern_string_value(part)?
            };
            let existing_part = vm.heap.raw_get(table, key);
            table = if let Some(t) = existing_part.as_table() {
                t
            } else if existing_part.is_nil() {
                let t = {
                    let mut vm = vm.oom_root_guard(&[SlotVal::table(table), key]);
                    vm.allocate_table_priced(0, 4, fuel::TABLE_COST)?
                };
                vm.raw_set_checked(table, key, SlotVal::table(t))?;
                t
            } else {
                return Err(vm.error(format_module_conflict(&name_bytes)));
            };
        }
        vm.raw_set_checked(vm.loaded, SlotVal::string(name), SlotVal::table(table))?;
        table
    };
    let mut vm = vm.root_guard();
    vm.push_root(SlotVal::table(table))?;
    vm.push_root(SlotVal::string(name))?;
    let name_key = SlotVal::string(vm.intern_bytes(b"_NAME")?);
    vm.push_root(name_key)?;
    if vm.index(SlotVal::table(table), name_key)?.is_nil() {
        let m_key = SlotVal::string(vm.intern_bytes(b"_M")?);
        vm.push_root(m_key)?;
        vm.set_index(SlotVal::table(table), m_key, SlotVal::table(table))?;
        vm.set_index(SlotVal::table(table), name_key, SlotVal::string(name))?;
        let package = vm.intern_string_value(module_package_prefix(&name_bytes))?;
        vm.push_root(package)?;
        let pkg_key = SlotVal::string(vm.intern_bytes(b"_PACKAGE")?);
        vm.push_root(pkg_key)?;
        vm.set_index(SlotVal::table(table), pkg_key, package)?;
    }
    if let Some(frame) = vm.frames.last() {
        let f = frame.function;
        vm.set_function_env(f, table);
    }
    for i in 1..args.count {
        vm.charge_fuel(1)?;
        let option = vm.stack[args.base + i];
        vm.call_meta(option, &[SlotVal::table(table)])?;
    }
    Ok(0)
}

fn seeall(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let meta = match vm.heap.table(table).metatable {
        Some(mt) => mt,
        None => {
            let mt = vm.allocate_table_priced(0, 1, fuel::TABLE_COST)?;
            vm.heap.set_metatable(table, Some(mt));
            mt
        }
    };
    let globals = vm.thread_env(vm.current);
    vm.raw_set_checked(
        meta,
        SlotVal::string(vm.names.index),
        SlotVal::table(globals),
    )?;
    Ok(0)
}
