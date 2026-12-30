//! Finds sources and makes functions of them, as the interpreter's library does.

use luagee_core::base::{
    self as core_base, SourcePrecheckError, format_cannot_open, format_error_loading_module,
    format_loader_miss, format_module_not_found, format_module_not_found_header, format_no_preload,
    module_path, precheck_source,
};
use luagee_core::fuel;
use luagee_core::{Limit, Limits, ModuleName, chunk_id, module_name};
use luagee_syntax::{CheckError, ParsedChunk, parse_and_check_with_stack_guard};

use super::super::call::{Args, Entry};
use super::super::error::{R, Thrown};
use super::super::lib::{self, LOADED as MODULES, LOADERS};
use super::super::share::Shared;
use super::super::{Func, NIL, Site, Text, UserData, Value, Vm};
use super::compile::compile;
use super::{Fault, Loaded, Loader, Validated, run};

/// How large the unit of a source gets: most instructions take no more than half of what the part of the tree they are
/// made of is counted as. Functions, loops and the ends of assignments have more to them than is written there.
fn estimate(source: &[u8], tree: &ParsedChunk) -> usize {
    let count = |word: &[u8]| source.windows(word.len()).filter(|w| *w == word).count();
    tree.size / 2
        + 128 * (count(b"function") + count(b"for") + count(b"while") + count(b"repeat"))
        + 64 * (count(b"=") + count(b"if"))
}

/// Puts the two searchers into `package.loaders`.
pub(super) fn open(vm: &mut Vm) -> R<()> {
    let searchers: [Entry; 2] = [search_preloaded, search_files];
    for (i, entry) in searchers.into_iter().enumerate() {
        let model = vm.native("_G", "require", [NIL; 3]);
        vm.funcs[model.at()].entry = entry;
        vm.put_int(LOADERS, i as i64 + 1, model)?;
    }
    Ok(())
}

/// The folders a process looks for files in, and nowhere else: neither where it is started nor where it lies.
#[cfg(feature = "fs")]
const PATH: &str = "LUAGEE_AOT_PATH";

/// Where a process finds its files.
#[cfg(feature = "fs")]
fn folders(limits: &Limits) -> impl luagee_core::Loader + 'static {
    let paths = std::env::var_os(PATH).unwrap_or_default();
    let folders: Vec<std::path::PathBuf> = if cfg!(target_family = "wasm") {
        // The standard library knows no lists of paths there.
        let paths = paths.to_string_lossy();
        paths.split(':').map(Into::into).collect()
    } else {
        std::env::split_paths(&paths).collect()
    };
    let size = limits.module_size as u64;
    // No path is no folder, and not the one the process happens to be in.
    let folders = folders.iter().filter(|path| !path.as_os_str().is_empty());
    let loaders = folders.filter_map(|folder| luagee_core::FolderLoader::new(folder, size).ok());
    let mut loaders: Vec<_> = loaders.collect();
    move |module: &ModuleName| {
        let mut sources = loaders.iter_mut();
        sources.find_map(|folder| luagee_core::Loader::load(folder, module))
    }
}

/// A runtime without files has none.
#[cfg(not(feature = "fs"))]
fn folders(_: &Limits) -> impl luagee_core::Loader + 'static {
    |_: &ModuleName| None
}

pub(super) fn call(vm: &mut Vm, loader: Loader, a: Args) -> R<usize> {
    match loader {
        Loader::Load => load_given(vm, a),
        Loader::LoadFile => load_file(vm, a),
        Loader::DoFile => do_file(vm, a),
        Loader::Require => require(vm, a),
        Loader::Module => module(vm, a),
    }
}

// --- sources ------------------------------------------------------------------------------------------------

/// Makes a function of a source with a name, parsing and validating it once via `luagee_syntax`.
pub(super) fn load(vm: &mut Vm, source: &[u8], name: Value) -> R<Loaded> {
    let shown = chunk_id(vm.bytes(name, &mut [0; 8]));
    let scripts_loaded = match precheck_source(
        source,
        &shown,
        &vm.x.limits,
        vm.x.loads.scripts_loaded,
        vm.x.loads.modules_loaded,
    ) {
        Ok(next) => next,
        Err(SourcePrecheckError::Bytecode(message)) => {
            return Ok(Err(Fault { line: 0, message }));
        }
        Err(SourcePrecheckError::Limit(limit)) => return Err(vm.end(limit)),
    };
    vm.x.loads.scripts_loaded = scripts_loaded;
    vm.x.loads.modules_loaded += 1;

    if vm.stack_below_floor() {
        return Err(vm.stack_overflow());
    }
    let limits = vm.x.limits.with_memory(vm.memory_left());
    let guard = vm.stack_floor_guard();
    let tree = match vm
        .with_core_fuel(|fuel| parse_and_check_with_stack_guard(source, &limits, fuel, guard))
    {
        Ok(tree) => tree,
        Err(CheckError::Limit(limit)) => return Err(vm.end(limit)),
        Err(CheckError::StackOverflow) => return Err(vm.stack_overflow()),
        Err(err) => {
            let (line, message) = err
                .format_for_chunk(&shown)
                .expect("non-limit error formats for chunk");
            return Ok(Err(Fault { line, message }));
        }
    };
    let slot = vm.x.loads.next();
    let both = tree.size.saturating_add(estimate(source, &tree));
    let unit = vm.passing(both, |vm| compile(vm, slot, name, shown, tree))?;
    let (size, unit) = (unit.size(), Shared::new(unit));
    let value = vm.new_user(0, UserData::Unit(Shared::clone(&unit)), size)?;
    vm.x.loads.add(unit);
    let globals = vm.environment().at() as u32;
    let f = run::function(value, slot, 0, Vec::new(), globals);
    Ok(Ok(vm.new_func(f)))
}

/// Validates `source` against the runtime's current syntax/compile limits without building a
/// dynamic `Unit` or spending script fuel.
pub(super) fn validate(vm: &mut Vm, source: &[u8], chunk: &str) -> R<Validated> {
    if vm.stack_below_floor() {
        return Err(vm.stack_overflow());
    }
    let limits = vm.x.limits.with_memory(vm.memory_left());
    let guard = vm.stack_floor_guard();
    let mut endless = luagee_core::Fuel {
        left: u64::MAX,
        limit: Limit::FuelPerCall,
    };
    match parse_and_check_with_stack_guard(source, &limits, &mut endless, guard) {
        Ok(_) => Ok(Ok(())),
        Err(CheckError::Limit(limit)) => Err(vm.end(limit)),
        Err(CheckError::StackOverflow) => Err(vm.stack_overflow()),
        Err(err) => {
            let (line, message) = err
                .format_for_chunk(chunk)
                .expect("non-limit error formats for chunk");
            Ok(Err(Fault { line, message }))
        }
    }
}

/// The same for the program, which pays for it (`prepaid` already paid while reading pieces).
fn load_paid(vm: &mut Vm, source: &[u8], name: Value, prepaid: u64) -> R<Result<Value, String>> {
    vm.pay(fuel::base_load_source(source.len()).saturating_sub(prepaid))?;
    let loaded = load(vm, source, name)?;
    Ok(loaded.map_err(|fault| fault.message))
}

/// What a name leads to.
enum Found {
    /// A function that was compiled, together with its canonical compile fuel.
    Compiled(Value, u64),
    Source(Vec<u8>),
}

/// Looks for a file: among those that were compiled, then where the host or the process keeps them. Else the reason
/// is given that there is none. What was compiled is part of the program, as its functions are: nobody's loader is
/// asked for it, and it counts against no limit on what is loaded.
fn find(vm: &mut Vm, name: &[u8], as_module: bool) -> Result<Found, String> {
    let program = vm.x.program;
    if as_module && vm.is_watching() {
        let slashed = |b: &u8| if *b == b'.' { b'/' } else { *b };
        let own = program
            .modules
            .iter()
            .find(|m| m.name.iter().map(slashed).eq(name.iter().copied()));
        if let Some(m) = own {
            let f = vm.module_chunk_func(m.index, m.entry, m.quick, m.proto);
            return Ok(Found::Compiled(f, m.compile_fuel));
        }
    }
    let compiled = program.files.iter().find(|f| f.name.as_bytes() == name);
    if let Some(file) = compiled {
        let mut f = Func::new(file.entry, file.quick, file.proto);
        f.env = vm.environment().at() as u32;
        // The compiled code of a file that is watched is for where the program itself runs it.
        f.fresh = vm.is_watching();
        return Ok(Found::Compiled(vm.new_func(f), file.compile_fuel));
    }
    let module = module_name(name)?;
    if vm.x.loads.loader.is_none() && vm.x.is_process {
        vm.x.loads.loader = Some(Box::new(folders(&vm.x.limits)));
    }
    let loader = vm.x.loads.loader.as_mut();
    let source = loader.and_then(|loader| loader.load(&module));
    source.map_or_else(
        || Err(format_module_not_found(name)),
        |source| Ok(Found::Source(source)),
    )
}

/// The function of a file's source, which goes by the file's name.
fn load_found(vm: &mut Vm, found: Found, name: &[u8]) -> R<Result<Value, String>> {
    match found {
        Found::Compiled(f, compile_fuel) => {
            if compile_fuel > 0 {
                vm.pay(compile_fuel)?;
            }
            Ok(Ok(f))
        }
        Found::Source(source) => vm.passing(source.capacity(), |vm| {
            let name = [b"@", name].concat();
            vm.check_length(name.len())?;
            let name = vm.str(&name);
            load_paid(vm, &source, name, 0)
        }),
    }
}

/// A name's text, which is paid for. One too long for any file is cut where it is just that: messages show less of it.
fn file_name(vm: &mut Vm, a: Args) -> R<Vec<u8>> {
    let name = vm.check_str(a, 0)?;
    let len = vm.str_len(name);
    vm.pay(fuel::base_module_name(len))?;
    let mut scratch = [0; 8];
    let keep = len.min(ModuleName::MAX_LENGTH + 1);
    Ok(vm.bytes(name, &mut scratch)[..keep].to_vec())
}

fn not_loaded(vm: &mut Vm, name: &[u8], message: &str) -> Thrown {
    vm.error(format_error_loading_module(name, message))
}

// --- the library's functions --------------------------------------------------------------------------------

/// `load` and `loadstring`: of a text, or of the pieces a function gives. A text without a name goes by itself.
fn load_given(vm: &mut Vm, a: Args) -> R<usize> {
    let given = vm.arg(a, 0);
    let name = match vm.arg(a, 1) {
        NIL => None,
        _ => Some(vm.check_str(a, 1)?),
    };
    let most = vm.x.limits.module_size;
    vm.with_text_up_to(most, |vm, source| {
        let mut prepaid = 0u64;
        let name = if given.is_func() {
            if let Err(error) = read(vm, given, source, &mut prepaid)? {
                return vm.ret_many(a, &[NIL, error]);
            }
            name.unwrap_or_else(|| vm.str(b"=(load)"))
        } else if given.is_str() || given.is_num() {
            let text = vm.check_str(a, 0)?;
            let len = vm.str_len(text);
            if len > most {
                return Err(vm.end(Limit::ModuleSize));
            }
            vm.add_unpaid(source, text, 0, len)?;
            name.unwrap_or(text)
        } else {
            return Err(vm.type_error(a, 0, "function"));
        };
        let loaded = load_paid(vm, source, name, prepaid)?;
        function_or_message(vm, a, loaded)
    })
}

fn function_or_message(vm: &mut Vm, a: Args, loaded: Result<Value, String>) -> R<usize> {
    match loaded {
        Ok(f) => vm.ret_many(a, &[f]),
        Err(message) => {
            let message = vm.str(message.as_bytes());
            vm.ret_many(a, &[NIL, message])
        }
    }
}

/// Reads the source a function gives piece by piece, up to nil or an empty one. An error in it is what `load` gives.
fn read(vm: &mut Vm, reader: Value, source: &mut Text, prepaid: &mut u64) -> R<Result<(), Value>> {
    let mut uncharged = 0usize;
    let calls = vm.trace_depth();
    loop {
        vm.pay(1_u64)?;
        let needs_c = vm.needs_caller_c_depth(reader);
        let called = if needs_c {
            vm.enter_c().and_then(|()| {
                let r = vm.nested_quick(reader, &[]);
                vm.leave_c();
                r
            })
        } else {
            vm.nested_quick(reader, &[])
        };
        let piece = match called {
            Ok(piece) => piece,
            Err(thrown) => {
                let message = vm.caught(thrown)?;
                vm.trace_cut(calls);
                return Ok(Err(message));
            }
        };
        let piece = match piece {
            NIL => return Ok(Ok(())),
            _ if piece.is_num() => vm.num_to_str(piece.f())?,
            _ if piece.is_str() => piece,
            _ => {
                let place = vm.place_of_caller();
                let message = [
                    &place[..],
                    core_base::ERR_READER_MUST_RETURN_STRING.as_bytes(),
                ]
                .concat();
                return Ok(Err(vm.str(&message)));
            }
        };
        let more = vm.str_len(piece);
        if more == 0 {
            return Ok(Ok(()));
        }
        if source.len().saturating_add(more) > vm.x.limits.module_size {
            return Err(vm.end(Limit::ModuleSize));
        }
        // A piece is paid at the compile price before it is copied, and load_paid charges only the remainder.
        let acc = uncharged.saturating_add(more);
        let price = fuel::base_load_source(acc);
        if price > 0 {
            vm.pay(price)?;
            *prepaid = prepaid.saturating_add(price);
        }
        uncharged = acc % fuel::SOURCE_BYTES_PER_FUEL;
        vm.add_unpaid(source, piece, 0, more)?;
    }
}

fn load_file(vm: &mut Vm, a: Args) -> R<usize> {
    if vm.arg(a, 0) == NIL {
        return function_or_message(vm, a, Err(core_base::ERR_NO_STDIN.to_owned()));
    }
    let name = file_name(vm, a)?;
    let found = find(vm, &name, false).map_err(|reason| format_cannot_open(&name, &reason));
    let loaded = match found {
        Ok(found) => load_found(vm, found, &name)?,
        Err(message) => Err(message),
    };
    function_or_message(vm, a, loaded)
}

fn do_file(vm: &mut Vm, a: Args) -> R<usize> {
    let name = file_name(vm, a)?;
    let found = find(vm, &name, false).map_err(|reason| vm.error(reason))?;
    let f = load_found(vm, found, &name)?;
    let f = f.map_err(|message| not_loaded(vm, &name, &message))?;
    let needs_c = vm.needs_caller_c_depth(f);
    if needs_c {
        vm.enter_c()?;
    }
    let results = vm.nested(f, Args { base: a.base, n: 0 });
    if needs_c {
        vm.leave_c();
    }
    results.map_err(|e| vm.nowhere(e))
}

/// `package.loaders[1]`.
fn search_preloaded(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let name = file_name(vm, a)?;
    let package = lib::library("package").unwrap_or(NIL);
    let preload = vm.get_field(package, "preload");
    if !preload.is_table() {
        return Err(vm.error(core_base::ERR_PRELOAD_MUST_BE_TABLE));
    }
    let loader = vm.get(preload, vm.arg(a, 0));
    if loader != NIL {
        return vm.ret(a, &[loader]);
    }
    let text = format_no_preload(&name);
    vm.ret_str(a, text.as_bytes())
}

/// `package.loaders[2]`.
fn search_files(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let name = file_name(vm, a)?;
    if name.len() > ModuleName::MAX_LENGTH
        && let Err(message) = module_name(&name)
    {
        return vm.ret_str(a, format!("\n\t{message}").as_bytes());
    }
    let path = module_path(&name);
    let found = match find(vm, &path, true) {
        Ok(found) => found,
        Err(reason) => {
            let text = format_loader_miss(&path, &reason);
            return vm.ret_str(a, text.as_bytes());
        }
    };
    match load_found(vm, found, &path)? {
        Ok(f) => vm.ret(a, &[f]),
        Err(message) => Err(not_loaded(vm, &name, &message)),
    }
}

fn require(vm: &mut Vm, a: Args) -> R<usize> {
    let maker = std::mem::take(&mut vm.x.maker);
    let text = file_name(vm, a)?;
    let name = vm.arg(a, 0);
    let loaded = vm.get(MODULES, name);
    if loaded == lib::LOADING {
        let _ = vm.load_module(name, NIL)?;
        return Ok(0);
    }
    if loaded.truthy() {
        return vm.ret(a, &[loaded]);
    }
    let package = lib::library("package").unwrap_or(NIL);
    let loaders = vm.get_field(package, "loaders");
    if !loaders.is_table() {
        return Err(vm.error(core_base::ERR_LOADERS_MUST_BE_TABLE));
    }
    let module = vm.holding(&[loaders, NIL], |vm, held| {
        let found = vm.with_text(|vm, message| {
            for i in 1.. {
                vm.pay(1_u64)?;
                let searcher = vm.t(loaders).get_int(i, vm.seed);
                if searcher == NIL {
                    break;
                }
                let found = vm.native_invoke(searcher, &[name])?;
                if found.is_func() {
                    return Ok(found);
                }
                vm.add_value(message, found)?;
            }
            let prefix = format_module_not_found_header(&text);
            let total = prefix.len().saturating_add(message.len());
            vm.pay(fuel::copy_bytes(total))?;
            let mut full = prefix.into_bytes();
            full.extend_from_slice(&message[..]);
            Err(vm.error(full))
        })?;
        vm.stack[held + 1] = found;
        vm.x.maker = maker;
        vm.load_module(name, found)
    })?;
    vm.ret(a, &[module])
}

/// `module(name, ...)`: the globals of the function that calls it become the module's table.
fn module(vm: &mut Vm, a: Args) -> R<usize> {
    let name = vm.check_str(a, 0)?;
    let table = vm.module(name, Site::NONE)?;
    vm.holding(&[table], |vm, _| {
        if let Some(f) = vm.innermost() {
            vm.funcs[f.at()].env = table.at() as u32;
        }
        for i in 1..a.n {
            vm.pay(1_u64)?;
            vm.native_invoke(vm.arg(a, i), &[table])?;
        }
        Ok(0)
    })
}

#[cfg(test)]
mod tests {
    use super::super::super::{HOLLOW, Vm};
    use super::{compile, estimate};
    use luagee_syntax::parse_and_check;

    #[test]
    fn a_unit_takes_no_more_than_it_was_estimated_to_before_it_was_made() {
        let many = |piece: &str| piece.repeat(500);
        let list = |piece: &str| format!("return {{ {} }}", many(piece));
        let sources = [
            many("a = a "),
            format!("local a {}", many("a = a.b.b.b.b.b.b ")),
            format!("local a {}", many("a = #########a ")),
            list("1, "),
            list("{}, "),
            list("function() end, "),
            format!(
                "local a, b, c {}",
                many("f(function() return a, b, c end) ")
            ),
            (0..500).map(|i| format!("name{i}() ")).collect(),
            many("for i = 1, 1 do end "),
            many("for i in a do end "),
            many("while a do break end "),
            many("repeat until a "),
            many("do local a, b, c end "),
            many("a, b, c = 1 "),
            many("do goto a ::a:: end "),
        ];
        let mut vm = Vm::new(&HOLLOW, 0);
        for source in sources {
            let mut fuel = luagee_core::Fuel {
                left: u64::MAX,
                limit: luagee_core::Limit::FuelPerCall,
            };
            let tree = parse_and_check(source.as_bytes(), &vm.x.limits, &mut fuel)
                .unwrap_or_else(|err| panic!("{err:?}"));
            let (most, name) = (estimate(source.as_bytes(), &tree), vm.str(b"=name"));
            let unit = compile(&mut vm, 0, name, "name".to_owned(), tree)
                .expect("compile within default stack");
            assert!(
                unit.size() <= most,
                "{} of {most}: {source:.40}",
                unit.size()
            );
        }
    }
}
