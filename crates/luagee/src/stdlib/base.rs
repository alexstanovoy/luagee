//! The base library: `print`, `type`, `pcall`, `setfenv`, `require`, ... Source-only loading, no files.

use crate::heap::Function;
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{Args, LuaError, Vm};
use crate::{Limit, ModuleName};

/// The most values a library function returns or unpacks at once (Lua 5.1's C stack limit).
pub(crate) const MAX_RESULTS: usize = 8000;

pub(super) fn open(vm: &mut Vm) -> Result<(), LuaError> {
    let globals = vm.globals;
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
        ("module", module),
        ("newproxy", newproxy),
        ("next", next),
        ("pairs", pairs),
        ("pcall", pcall),
        ("print", print),
        ("rawequal", rawequal),
        ("rawget", rawget),
        ("rawset", rawset),
        ("select", select),
        ("setfenv", setfenv),
        ("setmetatable", setmetatable),
        ("tonumber", tonumber),
        ("tostring", tostring),
        ("type", type_),
        ("unpack", unpack),
        ("xpcall", xpcall),
    ] {
        vm.register(globals, name, f)?;
    }
    let step = vm.native("ipairs_aux", ipairs_step, Vec::new())?;
    let ipairs = vm.native("ipairs", ipairs, vec![step])?;
    vm.set_field(globals, "ipairs", ipairs)?;
    vm.set_field(globals, "_G", SlotVal::Table(globals))?;
    let version = vm.new_string_slot(b"Lua 5.1")?;
    vm.set_field(globals, "_VERSION", version)?;
    let _package = init_package(vm)?;
    vm.set_field(vm.loaded, "_G", SlotVal::Table(globals))?;
    Ok(())
}

/// Opens the base globals (without `package`, `module`, `require`) for selective C-API loading.
pub(super) fn open_base_only(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    let globals = vm.globals;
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
        ("next", next),
        ("pairs", pairs),
        ("pcall", pcall),
        ("print", print),
        ("rawequal", rawequal),
        ("rawget", rawget),
        ("rawset", rawset),
        ("select", select),
        ("setfenv", setfenv),
        ("setmetatable", setmetatable),
        ("tonumber", tonumber),
        ("tostring", tostring),
        ("type", type_),
        ("unpack", unpack),
        ("xpcall", xpcall),
    ] {
        vm.register(globals, name, f)?;
    }
    let step = vm.native("ipairs_aux", ipairs_step, Vec::new())?;
    let ipairs = vm.native("ipairs", ipairs, vec![step])?;
    vm.set_field(globals, "ipairs", ipairs)?;
    vm.set_field(globals, "_G", SlotVal::Table(globals))?;
    let version = vm.new_string_slot(b"Lua 5.1")?;
    vm.set_field(globals, "_VERSION", version)?;
    vm.set_field(vm.loaded, "_G", SlotVal::Table(globals))?;
    Ok(globals)
}

/// Opens `package`, `module`, and `require` for selective C-API loading.
pub(super) fn open_package_only(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    let globals = vm.globals;
    vm.register(globals, "module", module)?;
    let package = init_package(vm)?;
    // If `table` or `string` was opened before `package`, wire up their lazy preload modules now.
    if let SlotVal::Table(table_lib) = vm.get_field(vm.loaded, "table")? {
        super::table::register_preloads(vm, table_lib)?;
    }
    if matches!(vm.get_field(vm.loaded, "string")?, SlotVal::Table(_)) {
        super::buffer::register_preload(vm)?;
    }
    Ok(package)
}

/// Builds the `package` table (`loaded`, `preload`, `loaders`, `seeall`), binds `require` to it, and caches it.
fn init_package(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    let globals = vm.globals;
    let package = vm.allocate_table(0, 4)?;
    vm.set_field(package, "loaded", SlotVal::Table(vm.loaded))?;
    let preload = vm.allocate_table(0, 0)?;
    vm.set_field(package, "preload", SlotVal::Table(preload))?;
    let loaders = vm.allocate_table(2, 0)?;
    let preload_loader = vm.native(
        "loader_preload",
        loader_preload,
        vec![SlotVal::Table(package)],
    )?;
    let host_loader = vm.native("loader_host", loader_host, Vec::new())?;
    vm.raw_set_checked(loaders, SlotVal::Number(1.0), preload_loader)?;
    vm.raw_set_checked(loaders, SlotVal::Number(2.0), host_loader)?;
    vm.set_field(package, "loaders", SlotVal::Table(loaders))?;
    vm.register(package, "seeall", seeall)?;
    vm.set_field(globals, "package", SlotVal::Table(package))?;
    // require reads package.loaders from this table, whatever the global `package` becomes, as in Lua 5.1.
    let require = vm.native("require", require, vec![SlotVal::Table(package)])?;
    vm.set_field(globals, "require", require)?;
    vm.set_field(vm.loaded, "package", SlotVal::Table(package))?;
    Ok(package)
}

fn assert(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let value = vm.check_any_slot(args, 0)?;
    if value.is_truthy() {
        return vm.return_top(args.count);
    }
    let error = match vm.arg_slot(args, 1) {
        // A string is raised as it is (its position added where a Lua caller locates it): no copy.
        SlotVal::String(s) => LuaError::runtime(
            vm.to_value(SlotVal::String(s)),
            crate::vm::Traceback::default(),
            false,
        ),
        // A number message is raised as its text, with a position, as LuaJIT does.
        SlotVal::Number(n) => {
            let text = vm.format_number(n)?;
            vm.error(text.into_bytes())
        }
        SlotVal::Nil if args.count < 2 => vm.error("assertion failed!"),
        // Any other message is raised as it is, as LuaJIT does.
        other => {
            return Err(LuaError::runtime(vm.to_value(other), vm.traceback(), true));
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

fn newproxy(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.check_args(args)?;
    vm.charge_fuel(crate::vm::ALLOCATION_FUEL)?;
    let metatable = match vm.arg_slot(args, 0) {
        SlotVal::Nil | SlotVal::Boolean(false) => None,
        SlotVal::Boolean(true) => {
            let mt = vm.allocate_table(0, 0)?;
            vm.heap.tables.get_mut(mt).proxy_meta = true;
            Some(mt)
        }
        other => {
            let valid = vm
                .metatable(other)
                .filter(|&mt| vm.heap.table(mt).proxy_meta);
            match valid {
                Some(mt) => Some(mt),
                None => return Err(vm.arg_error(args, 0, "boolean or proxy expected")),
            }
        }
    };
    let ud = vm
        .heap
        .new_userdata_charged(Box::new(Proxy), metatable, 0)?;
    vm.results_slots(&[SlotVal::Userdata(ud)])
}

fn collectgarbage(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    // Shared, not copied: an invalid option can be a string of any length.
    let option = vm.opt_string_arc(args, 0)?;
    let option = option.as_deref().unwrap_or(b"collect");
    match option {
        b"collect" => {
            vm.collect()?;
            vm.results_slots(&[SlotVal::Number(0.0)])
        }
        b"step" => {
            vm.collect()?;
            vm.results_slots(&[SlotVal::Boolean(true)])
        }
        b"count" => {
            let kilobytes = crate::number::div(vm.heap.memory as f64, 1024.0);
            vm.results_slots(&[SlotVal::Number(kilobytes)])
        }
        // The collector runs by the interpreter's own accounting; scripts cannot stop or tune it.
        b"stop" | b"restart" => vm.results_slots(&[SlotVal::Number(0.0)]),
        b"setpause" | b"setstepmul" => vm.results_slots(&[SlotVal::Number(200.0)]),
        _ => {
            let message = format!("invalid option '{}'", crate::shown(option));
            Err(vm.arg_error(args, 0, &message))
        }
    }
}

fn gcinfo(vm: &mut Vm, _args: Args) -> Result<usize, LuaError> {
    let kilobytes = (vm.heap.memory / 1024) as f64;
    vm.results_slots(&[SlotVal::Number(kilobytes)])
}

fn error(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let value = vm.arg_slot(args, 0);
    let level = vm.opt_integer(args, 1, 1)?;
    let value = vm.prefix_error_value(value, level)?;
    Err(LuaError::runtime(vm.to_value(value), vm.traceback(), true))
}

/// The function at a `getfenv`/`setfenv` level (1: the caller), or None for level 0 (the thread's globals).
fn function_at_level(vm: &mut Vm, args: Args, level: i64) -> Result<Option<SlotVal>, LuaError> {
    if level < 0 {
        return Err(vm.arg_error(args, 0, "level must be non-negative"));
    }
    if level == 0 {
        return Ok(None);
    }
    match vm.frame_at_level(level) {
        Some(frame) => Ok(Some(SlotVal::Function(frame.function))),
        None => Err(vm.arg_error(args, 0, "invalid level")),
    }
}

fn target_function(vm: &mut Vm, args: Args) -> Result<Option<SlotVal>, LuaError> {
    match vm.arg_slot(args, 0) {
        f @ SlotVal::Function(_) => Ok(Some(f)),
        SlotVal::Nil => function_at_level(vm, args, 1),
        _ => {
            let level = vm.check_integer(args, 0)?;
            function_at_level(vm, args, level)
        }
    }
}

fn getfenv(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let env = match target_function(vm, args)? {
        Some(SlotVal::Function(f)) => match vm.heap.functions.get(f) {
            Function::Lua { env, .. } => *env,
            Function::Native { .. } => vm.globals,
        },
        _ => vm.globals,
    };
    vm.results_slots(&[SlotVal::Table(env)])
}

fn setfenv(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 1)?;
    match target_function(vm, args)? {
        None => {
            vm.heap.barrier(SlotVal::Table(table));
            vm.globals = table;
            Ok(0)
        }
        Some(SlotVal::Function(f)) => {
            if !vm.set_function_env(f, table) {
                return Err(vm.error("'setfenv' cannot change environment of given object"));
            }
            vm.results_slots(&[SlotVal::Function(f)])
        }
        Some(_) => unreachable!("a level names a function"),
    }
}

fn getmetatable(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let value = vm.check_any_slot(args, 0)?;
    let Some(mt) = vm.metatable(value) else {
        return vm.results_slots(&[SlotVal::Nil]);
    };
    let protected = vm.heap.raw_get(mt, SlotVal::String(vm.names.metatable));
    if protected != SlotVal::Nil {
        return vm.results_slots(&[protected]);
    }
    vm.results_slots(&[SlotVal::Table(mt)])
}

fn setmetatable(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let metatable = match vm.arg_slot(args, 1) {
        SlotVal::Nil if args.count >= 2 => None,
        SlotVal::Table(mt) => Some(mt),
        _ => return Err(vm.arg_error(args, 1, "nil or table expected")),
    };
    if let Some(current) = vm.heap.table(table).metatable {
        if vm
            .heap
            .raw_get(current, SlotVal::String(vm.names.metatable))
            != SlotVal::Nil
        {
            return Err(vm.error("cannot change a protected metatable"));
        }
    }
    vm.heap.set_metatable(table, metatable);
    vm.results_slots(&[SlotVal::Table(table)])
}

fn ipairs_step(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let Some(i) = vm.check_integer(args, 1)?.checked_add(1) else {
        return vm.results_slots(&[SlotVal::Nil]);
    };
    let value = vm.heap.tables.get(table).get_int(i, &vm.heap.hasher);
    if value == SlotVal::Nil {
        return vm.results_slots(&[SlotVal::Nil]);
    }
    vm.results_slots(&[SlotVal::Number(i as f64), value])
}

fn ipairs(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.check_any_slot(args, 0)?;
    let table = vm.check_table_local(args, 0)?;
    // The same iterator every time, as LuaJIT gives it.
    let step = vm.native_upvalue(args, 0);
    vm.results_slots(&[step, SlotVal::Table(table), SlotVal::Number(0.0)])
}

fn next(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let key = vm.arg_slot(args, 1);
    match vm.table_next(table, key, true)? {
        Some((k, v)) => vm.results_slots(&[k, v]),
        None => vm.results_slots(&[SlotVal::Nil]),
    }
}

fn pairs(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    // LuaJIT asks for any value first, then for a table.
    vm.check_any_slot(args, 0)?;
    let table = vm.check_table_local(args, 0)?;
    let next_value = vm.get_field(vm.globals, "next")?;
    let next_value = match next_value {
        SlotVal::Function(_) => next_value,
        _ => vm.native("next", next, Vec::new())?,
    };
    vm.results_slots(&[next_value, SlotVal::Table(table), SlotVal::Nil])
}

fn protected_native(vm: &mut Vm, args: Args, xpcall: bool) -> Result<usize, LuaError> {
    let (slot, count, handler) = if xpcall {
        let handler = vm.check_any_slot(args, 1)?;
        let slot = args.base + args.count;
        vm.push(vm.arg_slot(args, 0))?;
        for i in 2..args.count {
            vm.push(vm.arg_slot(args, i))?;
        }
        (slot, args.count.saturating_sub(2), handler)
    } else {
        vm.check_any_slot(args, 0)?;
        (args.base, args.count - 1, SlotVal::Nil)
    };
    match vm.protect_with(handler, |vm| vm.call_value(slot, count))? {
        Ok(n) => {
            vm.reserve_stack(vm.stack.len() + 1)?;
            vm.stack.insert(slot, SlotVal::Boolean(true));
            Ok(n + 1)
        }
        Err(value) => {
            vm.stack.truncate(slot);
            vm.results_slots(&[SlotVal::Boolean(false), value])
        }
    }
}

fn pcall(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    protected_native(vm, args, false)
}

fn xpcall(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    protected_native(vm, args, true)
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
                return Err(vm.error("'tostring' must return a string to 'print'"));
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
    vm.results_slots(&[SlotVal::Boolean(Vm::raw_equal(a, b))])
}

fn rawget(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let key = vm.check_any_slot(args, 1)?;
    let value = vm.heap.raw_get(table, key);
    if value == SlotVal::Nil {
        vm.report_missing(vm.missing_namespace(table), key);
    }
    vm.results_slots(&[value])
}

fn rawset(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let key = vm.check_any_slot(args, 1)?;
    let value = vm.check_any_slot(args, 2)?;
    vm.raw_set_checked(table, key, value)?;
    vm.results_slots(&[SlotVal::Table(table)])
}

fn select(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let rest = args.count.saturating_sub(1) as i64;
    if let SlotVal::String(s) = vm.arg_slot(args, 0) {
        if vm.heap.string(s).first() == Some(&b'#') {
            return vm.results_slots(&[SlotVal::Number(rest as f64)]);
        }
    }
    let n = i64::from(crate::number::to_int32_indefinite(
        vm.check_number(args, 0)?,
    ));
    let first = if n < 0 { rest + n } else { n - 1 };
    if n == 0 || first < 0 {
        return Err(vm.arg_error(args, 0, "index out of range"));
    }
    vm.return_top(rest as usize - first.min(rest) as usize)
}

fn tonumber(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let value = vm.check_any_slot(args, 0)?;
    let base = vm.opt_integer(args, 1, 10)?;
    if base == 10 {
        let n = vm
            .coerce_number(value)?
            .map_or(SlotVal::Nil, SlotVal::Number);
        return vm.results_slots(&[n]);
    }
    // LuaJIT asks for the string before it checks the base.
    let s = vm.check_string_local(args, 0)?;
    if !(2..=36).contains(&base) {
        return Err(vm.arg_error(args, 1, "base out of range"));
    }
    vm.charge_fuel(vm.heap.string(s).len() as u64 / 16)?;
    let text = vm.heap.string(s);
    let result = parse_in_base(text, base as u32).map_or(SlotVal::Nil, SlotVal::Number);
    vm.results_slots(&[result])
}

/// `tonumber(s, base)`: an optional sign and `0x` (base 16), digits in the base, surrounding whitespace.
fn parse_in_base(text: &[u8], base: u32) -> Option<f64> {
    let text = std::str::from_utf8(text)
        .ok()?
        .trim_matches(|c: char| c.is_ascii_whitespace() || c == '\u{b}');
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let digits = if base == 16 {
        digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
            .unwrap_or(digits)
    } else {
        digits
    };
    if digits.is_empty() {
        return None;
    }
    let mut value = 0u64;
    for c in digits.chars() {
        let digit = c.to_digit(base)?;
        value = value
            .saturating_mul(u64::from(base))
            .saturating_add(u64::from(digit));
    }
    let magnitude = value as f64;
    Some(if negative {
        crate::number::neg(magnitude)
    } else {
        magnitude
    })
}

fn tostring(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let value = vm.check_any_slot(args, 0)?;
    let shown = vm.display_value(value)?;
    vm.results_slots(&[shown])
}

fn type_(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let value = vm.check_any_slot(args, 0)?;
    vm.push_string(value.type_name().as_bytes())
}

fn unpack(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let first = vm.opt_integer(args, 1, 1)?;
    let last = match vm.arg_slot(args, 2) {
        SlotVal::Nil => vm.heap.table(table).border() as i64,
        _ => vm.check_integer(args, 2)?,
    };
    if first > last {
        return Ok(0);
    }
    let count = (last as i128 - first as i128 + 1) as u128;
    if count >= MAX_RESULTS as u128 {
        return Err(vm.error("too many results to unpack"));
    }
    vm.charge_fuel(count as u64)?;
    for i in first..=last {
        let value = vm.heap.tables.get(table).get_int(i, &vm.heap.hasher);
        vm.push(value)?;
    }
    Ok(count as usize)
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
    if source.first() == Some(&0x1b) {
        return Ok(Err((
            0,
            format!("{chunk}: cannot load bytecode: only source text is accepted"),
        )));
    }
    if source.len() > vm.limits.module_size {
        return Err(LuaError::Limit(Limit::ModuleSize));
    }
    let scripts_loaded = vm.scripts_loaded.saturating_add(source.len());
    if scripts_loaded > vm.limits.scripts_size {
        return Err(LuaError::Limit(Limit::ScriptsSize));
    }
    if vm.modules_loaded >= vm.limits.module_count {
        return Err(LuaError::Limit(Limit::ModuleCount));
    }
    vm.scripts_loaded = scripts_loaded;
    vm.modules_loaded += 1;
    vm.charge_fuel((source.len() as u64 / 4).saturating_sub(prepaid))?;
    crate::lua::compile_chunk(vm, source, name, chunk)
}

/// Lua's chunk names as LuaJIT shortens them (`lj_debug_shortname`, with LuaJIT's LUA_IDSIZE of 60): `=name` as is,
/// `@file` as the file (its last part when long), anything else as `[string "first line..."]`.
pub(crate) fn chunk_id(name: &[u8]) -> String {
    const ID_SIZE: usize = 60;
    // C's strings end at the first NUL.
    fn c_string(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(crate::c_string_prefix(bytes))
    }
    match name.first() {
        Some(b'=') => c_string(&name[1..name.len().min(ID_SIZE)]).into_owned(),
        Some(b'@') if name.len() > ID_SIZE => {
            format!("...{}", c_string(&name[name.len() - (ID_SIZE - 4)..]))
        }
        Some(b'@') => c_string(&name[1..]).into_owned(),
        _ => {
            // Up to the first control character, and shorter still when that is not the end.
            let len = name
                .iter()
                .take(ID_SIZE - 12)
                .take_while(|&&c| c >= b' ')
                .count();
            if name.get(len).is_none_or(|&c| c == 0) {
                format!("[string \"{}\"]", c_string(&name[..len]))
            } else {
                format!(
                    "[string \"{}...\"]",
                    c_string(&name[..len.min(ID_SIZE - 15)])
                )
            }
        }
    }
}

fn loaded_result(vm: &mut Vm, compiled: Result<SlotVal, (u32, String)>) -> Result<usize, LuaError> {
    match compiled {
        Ok(function) => vm.results_slots(&[function]),
        Err((_, message)) => {
            let message = vm.new_string_slot(message.as_bytes())?;
            vm.results_slots(&[SlotVal::Nil, message])
        }
    }
}

fn load(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let chunk = vm.arg_slot(args, 0);
    let given = vm.opt_string_local(args, 1)?;
    let mut vm = vm.root_guard();
    if let Some(name) = given {
        vm.push_root(SlotVal::String(name))?;
    }
    let mut prepaid = 0u64;
    let mut uncharged = 0usize;
    // A string is shared, not copied; a reader's pieces are read into `read`.
    let mut read = Vec::new();
    let (shared, source_name) = match chunk {
        SlotVal::String(_) | SlotVal::Number(_) => {
            let text = vm.check_string_local(args, 0)?;
            (Some(vm.heap.string_arc(text)), Some(text))
        }
        SlotVal::Function(_) => {
            let source = &mut read;
            loop {
                // An error in the reader is load's failure, as in LuaJIT: nil and the error.
                let piece = match vm.protect(|vm| vm.call_meta(chunk, &[]))? {
                    Ok(piece) => piece,
                    Err(error) => return vm.results_slots(&[SlotVal::Nil, error]),
                };
                match piece {
                    SlotVal::Nil => break,
                    SlotVal::String(s) => {
                        let bytes = vm.heap.string(s);
                        if bytes.is_empty() {
                            break;
                        }
                        if source.len().saturating_add(bytes.len()) > vm.limits.module_size {
                            return Err(LuaError::Limit(Limit::ModuleSize));
                        }
                        // A piece is paid at the compile price before it is copied: a reader that then fails has
                        // paid for what it read, and the compile charges only the rest.
                        let acc = uncharged.saturating_add(bytes.len());
                        let price = (acc / 4) as u64;
                        crate::work::visit(crate::work::Work::Bytes, bytes.len());
                        if price > 0 {
                            vm.charge_fuel(price)?;
                            prepaid = prepaid.saturating_add(price);
                        }
                        uncharged = acc % 4;
                        source.extend_from_slice(vm.heap.string(s));
                    }
                    _ => {
                        let mut message = vm.where_(1);
                        message.extend_from_slice(b"reader function must return a string");
                        let message = vm.new_string_slot(&message)?;
                        return vm.results_slots(&[SlotVal::Nil, message]);
                    }
                }
            }
            (None, None)
        }
        _ => return Err(vm.arg_type_error(args, 0, "function")),
    };
    let source = shared.as_deref().unwrap_or(&read);
    // Without a name, a string chunk is named by its source, as in Lua, and a reader's chunk is "=(load)".
    let name = match (given, source_name) {
        (Some(name), _) | (None, Some(name)) => name,
        (None, None) => vm.heap.intern(b"=(load)")?,
    };
    let shown = chunk_id(vm.heap.string(name));
    let compiled = compile(&mut vm, source, name, &shown, prepaid)?;
    loaded_result(&mut vm, compiled)
}

/// Validates `name` as a [`ModuleName`] and reads its source through the host's loader.
/// Returns `Err(reason)` on invalid name or missing module without raising a Lua error.
fn read_module_source(vm: &mut Vm, name: &[u8]) -> Result<Vec<u8>, String> {
    if name.len() > ModuleName::MAX_LENGTH {
        return Err(format!(
            "bad module name '{}': {}",
            crate::shown(name),
            crate::ModuleNameError::TooLong
        ));
    }
    let raw = match std::str::from_utf8(name) {
        Ok(raw) => raw,
        Err(_) => {
            return Err(format!(
                "bad module name '{}': module name must be valid UTF-8",
                crate::shown(name)
            ));
        }
    };
    let module: ModuleName = match raw.parse() {
        Ok(module) => module,
        Err(e) => {
            return Err(format!("bad module name '{}': {e}", crate::shown(name)));
        }
    };
    let source = match vm.loader.as_mut() {
        Some(loader) => loader.load(&module),
        None => None,
    };
    source.ok_or_else(|| format!("module '{}' not found", crate::shown(name)))
}

/// Reads a module through the host's loader, raising a Lua error on invalid name or missing module.
fn read_module(vm: &mut Vm, name: &[u8]) -> Result<Vec<u8>, LuaError> {
    read_module_source(vm, name).map_err(|message| vm.error(message))
}

fn run_module(vm: &mut Vm, name: &[u8], arg: Option<SlotVal>) -> Result<usize, LuaError> {
    let source = read_module(vm, name)?;
    let raw = std::str::from_utf8(name).expect("read_module validated UTF-8");
    let chunk = format!("@{raw}");
    let source_name = vm.heap.intern(chunk.as_bytes())?;
    let function = match compile(vm, &source, source_name, &chunk_id(chunk.as_bytes()), 0)? {
        Ok(function) => function,
        Err((_, message)) => {
            return Err(vm.error(format!(
                "error loading module '{}':\n\t{message}",
                crate::shown(name)
            )));
        }
    };
    let slot = vm.stack.len();
    vm.push(function)?;
    let count = match arg {
        Some(value) => {
            vm.push(value)?;
            1
        }
        None => 0,
    };
    vm.call_value(slot, count)
}

/// A module name argument, refused at once when it is too long to be one (so no work scales with a huge string).
fn module_argument(vm: &mut Vm, args: Args) -> Result<LocalHandle, LuaError> {
    let name = vm.check_string_local(args, 0)?;
    let length = vm.heap.string(name).len();
    vm.charge_fuel(1 + length as u64 / 16)?;
    if length > ModuleName::MAX_LENGTH {
        let shown = crate::shown(vm.heap.string(name));
        return Err(vm.error(format!(
            "bad module name '{shown}': {}",
            crate::ModuleNameError::TooLong
        )));
    }
    Ok(name)
}

fn loadfile(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let Some(name) = vm.opt_string_local(args, 0)? else {
        let message = vm.new_string_slot(b"cannot open stdin: stdin is unavailable in sandbox")?;
        return vm.results_slots(&[SlotVal::Nil, message]);
    };
    let name_bytes = vm.heap.string_arc(name);
    vm.charge_fuel(1 + name_bytes.len() as u64 / 16)?;
    let source = match read_module_source(vm, &name_bytes) {
        Ok(source) => source,
        Err(reason) => {
            let message = format!("cannot open '{}': {reason}", crate::shown(&name_bytes));
            let message = vm.new_string_slot(message.as_bytes())?;
            return vm.results_slots(&[SlotVal::Nil, message]);
        }
    };
    let raw = std::str::from_utf8(&name_bytes).expect("read_module_source validated UTF-8");
    let chunk = format!("@{raw}");
    let source_name = vm.heap.intern(chunk.as_bytes())?;
    let mut vm = vm.root_guard();
    vm.push_root(SlotVal::String(source_name))?;
    let compiled = compile(
        &mut vm,
        &source,
        source_name,
        &chunk_id(chunk.as_bytes()),
        0,
    )?;
    loaded_result(&mut vm, compiled)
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
    vm.charge_fuel(1 + vm.heap.string(name).len() as u64 / 16)?;
    let SlotVal::Table(package) = vm.native_upvalue(args, 0) else {
        unreachable!("loader_preload is made with the package table")
    };
    let SlotVal::Table(preload) = vm.get_field(package, "preload")? else {
        return Err(vm.error("'package.preload' must be a table"));
    };
    match vm.heap.raw_get(preload, SlotVal::String(name)) {
        SlotVal::Nil => {
            let message = format!(
                "\n\tno field package.preload['{}']",
                crate::shown(vm.heap.string(name))
            );
            vm.push_string(message.as_bytes())
        }
        loader => vm.results_slots(&[loader]),
    }
}

/// `package.loaders[2]`: loads a module through the host's configured [`crate::Loader`], respecting [`ModuleName`]
/// confinement and source-only limits.
fn loader_host(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let name = vm.check_string_local(args, 0)?;
    let name_bytes = vm.heap.string_arc(name);
    vm.charge_fuel(1 + name_bytes.len() as u64 / 16)?;
    if name_bytes.len() > ModuleName::MAX_LENGTH {
        let message = format!(
            "\n\tbad module name '{}': {}",
            crate::shown(&name_bytes),
            crate::ModuleNameError::TooLong
        );
        return vm.push_string(message.as_bytes());
    }
    let path: Vec<u8> = name_bytes
        .iter()
        .map(|&c| if c == b'.' { b'/' } else { c })
        .collect();
    let source = match read_module_source(vm, &path) {
        Ok(source) => source,
        Err(reason) => {
            let message = if reason.starts_with("module '") && reason.ends_with("' not found") {
                format!("\n\tno module '{}'", crate::shown(&path))
            } else {
                format!("\n\t{reason}")
            };
            return vm.push_string(message.as_bytes());
        }
    };
    let raw = std::str::from_utf8(&path).expect("read_module_source validated UTF-8");
    let chunk = format!("@{raw}");
    let source_name = vm.heap.intern(chunk.as_bytes())?;
    let mut vm = vm.root_guard();
    vm.push_root(SlotVal::String(source_name))?;
    match compile(
        &mut vm,
        &source,
        source_name,
        &chunk_id(chunk.as_bytes()),
        0,
    )? {
        Ok(function) => vm.results_slots(&[function]),
        Err((_, message)) => Err(vm.error(format!(
            "error loading module '{}':\n\t{message}",
            crate::shown(&name_bytes)
        ))),
    }
}

fn require(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let name = vm.check_string_local(args, 0)?;
    vm.charge_fuel(1 + vm.heap.string(name).len() as u64 / 16)?;
    let SlotVal::Table(package) = vm.native_upvalue(args, 0) else {
        unreachable!("require is made with the package table")
    };
    let mut vm = vm.root_guard();
    vm.push_root(SlotVal::String(name))?;
    let loaded = vm.heap.raw_get(vm.loaded, SlotVal::String(name));
    if loaded.is_truthy() {
        if loaded == SlotVal::Table(vm.loaded) {
            let text = crate::shown(vm.heap.string(name));
            return Err(vm.error(format!("loop or previous error loading module '{text}'")));
        }
        return vm.results_slots(&[loaded]);
    }
    let SlotVal::Table(loaders) = vm.get_field(package, "loaders")? else {
        return Err(vm.error("'package.loaders' must be a table"));
    };
    vm.push_root(SlotVal::Table(loaders))?;
    let mut found = SlotVal::Nil;
    let not_found = vm.with_buf(|vm, detail| {
        let mut index = 1i64;
        loop {
            vm.charge_fuel(1)?;
            let searcher = vm.heap.tables.get(loaders).get_int(index, &vm.heap.hasher);
            if searcher == SlotVal::Nil {
                let prefix = format!("module '{}' not found:", crate::shown(vm.heap.string(name)));
                let prefix_len = prefix.len();
                let mut message = detail.take_bytes();
                let total = prefix_len.saturating_add(message.len());
                vm.charge_fuel((total / 16) as u64)?;
                crate::work::visit(crate::work::Work::Bytes, total);
                vm.heap.add_transient(prefix_len)?;
                message.splice(0..0, prefix.into_bytes());
                let err = vm.error(message);
                vm.heap.release_transient(prefix_len);
                return Ok(Some(err));
            }
            let result = vm.call_meta(searcher, &[SlotVal::String(name)])?;
            match result {
                SlotVal::Function(_) => {
                    found = result;
                    return Ok(None);
                }
                SlotVal::String(_) | SlotVal::Number(_) => {
                    let _ = detail.extend_value(vm, result)?;
                }
                _ => {}
            }
            index = index.saturating_add(1);
        }
    })?;
    if let Some(err) = not_found {
        return Err(err);
    }
    vm.push_root(found)?;
    // While a module runs, its entry is a sentinel (the loaded table itself), so a cycle is an error.
    let loaded_table = vm.loaded;
    vm.raw_set_checked(
        loaded_table,
        SlotVal::String(name),
        SlotVal::Table(loaded_table),
    )?;
    let result = match vm.call_meta(found, &[SlotVal::String(name)]) {
        Ok(result) => result,
        Err(e) => {
            let loaded_table = vm.loaded;
            vm.heap.clear_existing(loaded_table, SlotVal::String(name));
            return Err(e);
        }
    };
    let loaded_table = vm.loaded;
    let current = vm.heap.raw_get(loaded_table, SlotVal::String(name));
    let value = if result != SlotVal::Nil {
        result
    } else if current != SlotVal::Table(loaded_table) {
        current
    } else {
        SlotVal::Boolean(true)
    };
    if let Err(error) = vm.raw_set_checked(loaded_table, SlotVal::String(name), value) {
        vm.heap.clear_existing(loaded_table, SlotVal::String(name));
        return Err(error);
    }
    vm.results_slots(&[value])
}

fn module(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let name = vm.check_string_local(args, 0)?;
    vm.charge_fuel(1 + vm.heap.string(name).len() as u64 / 16)?;
    let name_bytes = vm.heap.string(name).to_vec();
    let existing = vm.heap.raw_get(vm.loaded, SlotVal::String(name));
    let table = match existing {
        // The loaded table itself is require's mark of a module still loading, not a module.
        SlotVal::Table(t) if t != vm.loaded => t,
        _ => {
            // Find or make the nested tables of `a.b.c` in the globals.
            let mut table = vm.globals;
            for part in name_bytes.split(|&c| c == b'.') {
                let key = vm.new_string_slot(part)?;
                table = match vm.heap.raw_get(table, key) {
                    SlotVal::Table(t) => t,
                    SlotVal::Nil => {
                        let t = vm.allocate_table(0, 4)?;
                        vm.raw_set_checked(table, key, SlotVal::Table(t))?;
                        t
                    }
                    _ => {
                        return Err(vm.error(format!(
                            "name conflict for module '{}'",
                            crate::shown(&name_bytes)
                        )));
                    }
                };
            }
            vm.raw_set_checked(vm.loaded, SlotVal::String(name), SlotVal::Table(table))?;
            table
        }
    };
    if vm.get_field(table, "_NAME")? == SlotVal::Nil {
        vm.set_field(table, "_M", SlotVal::Table(table))?;
        vm.set_field(table, "_NAME", SlotVal::String(name))?;
        let package = match name_bytes.iter().rposition(|&c| c == b'.') {
            Some(dot) => &name_bytes[..=dot],
            None => &[][..],
        };
        let package = vm.new_string_slot(package)?;
        vm.set_field(table, "_PACKAGE", package)?;
    }
    if let Some(frame) = vm.frames.last() {
        let f = frame.function;
        vm.set_function_env(f, table);
    }
    let mut vm = vm.root_guard();
    vm.push_root(SlotVal::Table(table))?;
    for i in 1..args.count {
        let option = vm.stack[args.base + i];
        vm.call_meta(option, &[SlotVal::Table(table)])?;
    }
    Ok(0)
}

fn seeall(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let table = vm.check_table_local(args, 0)?;
    let meta = match vm.heap.table(table).metatable {
        Some(mt) => mt,
        None => {
            let mt = vm.allocate_table(0, 1)?;
            vm.heap.set_metatable(table, Some(mt));
            mt
        }
    };
    let globals = vm.globals;
    vm.raw_set_checked(
        meta,
        SlotVal::String(vm.names.index),
        SlotVal::Table(globals),
    )?;
    Ok(0)
}
