//! Finds sources and makes functions of them, as the interpreter's library does.

use luagee::aot::{chunk_id, module_name, parse, shown};
use luagee::{Error, Keys, Limits, Lua, ModuleName};

use super::super::call::{Args, Entry};
use super::super::error::{Kind, R, Thrown};
use super::super::fuel::BYTES;
use super::super::lib::{self, LOADED as MODULES, LOADERS};
use super::super::share::Shared;
use super::super::{Func, NIL, Site, UserData, Value, Vm};
use super::compile::compile;
use super::{Fault, Loaded, Loader, run};

/// So many bytes of source are read for one unit of fuel.
const SOURCE: usize = 4;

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
fn folders(limits: &Limits) -> impl luagee::Loader + 'static {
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
    let loaders = folders.filter_map(|folder| luagee::FolderLoader::new(folder, size).ok());
    let mut loaders: Vec<_> = loaders.collect();
    move |module: &ModuleName| {
        let mut sources = loaders.iter_mut();
        sources.find_map(|folder| luagee::Loader::load(folder, module))
    }
}

/// A runtime without files has none.
#[cfg(not(feature = "fs"))]
fn folders(_: &Limits) -> impl luagee::Loader + 'static {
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

/// Makes a function of a source with a name.
pub(super) fn load(vm: &mut Vm, source: &[u8], name: &[u8]) -> R<Loaded> {
    let shown = chunk_id(name);
    if let Err(fault) = check(vm, source, &shown)? {
        return Ok(Err(fault));
    }
    let tree = parse(source, &vm.x.limits);
    let (block, end_line) = match tree {
        Ok(tree) => tree,
        Err((line, message)) => {
            let message = format!("{shown}:{line}: {message}");
            return Ok(Err(Fault { line, message }));
        }
    };
    let slot = vm.x.loads.next();
    let unit = compile(vm, slot, name, shown, (&block, end_line));
    drop(block);
    let (size, unit) = (unit.size(), Shared::new(unit));
    let value = vm.new_user(0, UserData::Unit(Shared::clone(&unit)), size)?;
    vm.x.loads.add(unit);
    let globals = vm.environment().at() as u32;
    let f = run::function(value, slot, 0, Vec::new(), globals);
    Ok(Ok(vm.new_func(f)))
}

/// The same for the program, which pays for it.
fn load_paid(vm: &mut Vm, source: &[u8], name: &[u8]) -> R<Result<Value, String>> {
    vm.pay(source.len() / SOURCE)?;
    let loaded = load(vm, source, name)?;
    Ok(loaded.map_err(|fault| fault.message))
}

/// Has the interpreter compile a source. It counts what it is given over the program's whole life, and has the memory
/// that is left.
fn check(vm: &mut Vm, source: &[u8], shown: &str) -> R<Result<(), Fault>> {
    let mut limits = vm.x.limits;
    limits.memory = vm.memory_left().max(Limits::MIN_MEMORY);
    let mut interpreter = match vm.x.loads.interpreter.take() {
        Some(interpreter) => interpreter,
        None => {
            let keys = Keys {
                hash: [0; 2],
                random: 0,
            };
            let made = Lua::new(limits, keys);
            Box::new(made.map_err(|error| vm.error(error.to_string()))?)
        }
    };
    let Some(lua) = interpreter.downcast_mut::<Lua>() else {
        unreachable!("it was made here");
    };
    let checked = lua.set_limits(limits).and_then(|()| {
        lua.load(shown, source)?;
        Ok(())
    });
    // Its functions are never called.
    let collected = lua.collect();
    let size = lua.memory();
    let before = std::mem::replace(&mut vm.x.loads.interpreter_size, size);
    vm.x.loads.interpreter = Some(interpreter);
    vm.count_aside(size as isize - before as isize);
    match checked.and(collected) {
        Ok(()) => Ok(Ok(())),
        Err(Error::Syntax { line, message, .. }) => Ok(Err(Fault { line, message })),
        Err(Error::Limit(limit)) => Err(vm.thrown(Kind::Limit(limit))),
        Err(error) => Err(vm.error(error.to_string())),
    }
}

/// What a name leads to.
enum Found {
    /// A function that was compiled.
    Compiled(Value),
    Source(Vec<u8>),
}

/// Looks for a file: among those that were compiled, then where the host or the process keeps them. Else the reason
/// is given that there is none.
fn find(vm: &mut Vm, name: &[u8]) -> Result<Found, String> {
    let program = vm.x.program;
    let compiled = program.files.iter().find(|f| f.name.as_bytes() == name);
    if let Some(file) = compiled {
        let mut f = Func::new(file.entry, file.quick, file.proto);
        f.env = vm.environment().at() as u32;
        return Ok(Found::Compiled(vm.new_func(f)));
    }
    let module = module_name(name)?;
    if vm.x.loads.loader.is_none() && vm.x.is_process {
        vm.x.loads.loader = Some(Box::new(folders(&vm.x.limits)));
    }
    let loader = vm.x.loads.loader.as_mut();
    let source = loader.and_then(|loader| loader.load(&module));
    source.map_or_else(
        || Err(format!("module '{}' not found", shown(name))),
        |source| Ok(Found::Source(source)),
    )
}

/// The function of a file's source, which goes by the file's name.
fn load_found(vm: &mut Vm, found: Found, name: &[u8]) -> R<Result<Value, String>> {
    match found {
        Found::Compiled(f) => Ok(Ok(f)),
        Found::Source(source) => {
            vm.admit(source.len())?;
            load_paid(vm, &source, &[b"@", name].concat())
        }
    }
}

/// A name's text, which is paid for. One too long for any file is cut where it is just that: messages show less of it.
fn file_name(vm: &mut Vm, a: Args) -> R<Vec<u8>> {
    let name = vm.check_str(a, 0)?;
    let len = vm.str_len(name);
    vm.pay(1 + len / BYTES)?;
    let name = vm.slice(name, 0, len.min(ModuleName::MAX_LENGTH + 1))?;
    Ok(vm.text(name))
}

fn not_loaded(vm: &mut Vm, name: &[u8], message: &str) -> Thrown {
    let name = shown(name);
    vm.error(format!("error loading module '{name}':\n\t{message}"))
}

// --- the library's functions --------------------------------------------------------------------------------

/// `load` and `loadstring`: of a text, or of the pieces a function gives.
fn load_given(vm: &mut Vm, a: Args) -> R<usize> {
    let given = vm.arg(a, 0);
    let name = match vm.arg(a, 1) {
        NIL => None,
        _ => {
            let name = vm.check_str(a, 1)?;
            Some(vm.text(name))
        }
    };
    let (source, name) = if given.is_func() {
        match read(vm, given)? {
            Ok(source) => (source, name.unwrap_or_else(|| b"=(load)".to_vec())),
            Err(error) => return vm.ret_many(a, &[NIL, error]),
        }
    } else if given.is_str() || given.is_num() {
        let text = vm.check_str(a, 0)?;
        let source = vm.text(text);
        let name = name.unwrap_or_else(|| source.clone());
        (source, name)
    } else {
        return Err(vm.type_error(a, 0, "function"));
    };
    let loaded = load_paid(vm, &source, &name)?;
    function_or_message(vm, a, loaded)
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

/// The source a function gives piece by piece, up to nil or an empty one. An error in it is what `load` gives.
fn read(vm: &mut Vm, reader: Value) -> R<Result<Vec<u8>, Value>> {
    let mut source = Vec::new();
    loop {
        let piece = match vm.nested_quick(reader, &[]) {
            Ok(piece) => piece,
            Err(thrown) => return vm.caught(thrown).map(Err),
        };
        if !(piece == NIL || piece.is_str() || piece.is_num()) {
            let place = vm.place_of_caller();
            let message = [&place[..], b"reader function must return a string"].concat();
            return Ok(Err(vm.str(&message)));
        }
        let before = source.len();
        if piece != NIL {
            if piece.is_str() {
                let more = vm.str_len(piece);
                vm.admit(source.len() + more)?;
                if source.len() + more > vm.x.limits.module_size {
                    return Err(vm.thrown(Kind::Limit(luagee::Limit::ModuleSize)));
                }
            }
            vm.append(&mut source, piece);
        }
        if source.len() == before {
            return Ok(Ok(source));
        }
        vm.pay((source.len() - before) / SOURCE)?;
    }
}

fn load_file(vm: &mut Vm, a: Args) -> R<usize> {
    if vm.arg(a, 0) == NIL {
        let message = "cannot open stdin: stdin is unavailable in sandbox".to_owned();
        return function_or_message(vm, a, Err(message));
    }
    let name = file_name(vm, a)?;
    let found =
        find(vm, &name).map_err(|reason| format!("cannot open '{}': {reason}", shown(&name)));
    let loaded = match found {
        Ok(found) => load_found(vm, found, &name)?,
        Err(message) => Err(message),
    };
    function_or_message(vm, a, loaded)
}

fn do_file(vm: &mut Vm, a: Args) -> R<usize> {
    let name = file_name(vm, a)?;
    let found = find(vm, &name).map_err(|reason| vm.error(reason))?;
    let f = load_found(vm, found, &name)?;
    let f = f.map_err(|message| not_loaded(vm, &name, &message))?;
    let results = vm.nested(f, Args { base: a.base, n: 0 });
    results.map_err(|e| vm.nowhere(e))
}

/// `package.loaders[1]`.
fn search_preloaded(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let name = file_name(vm, a)?;
    let package = lib::library("package").unwrap_or(NIL);
    let preload = vm.get_field(package, "preload");
    if !preload.is_table() {
        return Err(vm.error("'package.preload' must be a table"));
    }
    let loader = vm.get(preload, vm.arg(a, 0));
    if loader != NIL {
        return vm.ret(a, &[loader]);
    }
    let text = format!("\n\tno field package.preload['{}']", shown(&name));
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
    let path: Vec<u8> = name
        .iter()
        .map(|b| if *b == b'.' { b'/' } else { *b })
        .collect();
    let found = match find(vm, &path) {
        Ok(found) => found,
        Err(reason) => {
            let shown = shown(&path);
            let none = reason == format!("module '{shown}' not found");
            let text = if none {
                format!("\n\tno module '{shown}'")
            } else {
                format!("\n\t{reason}")
            };
            return vm.ret_str(a, text.as_bytes());
        }
    };
    match load_found(vm, found, &path)? {
        Ok(f) => vm.ret(a, &[f]),
        Err(message) => Err(not_loaded(vm, &name, &message)),
    }
}

fn require(vm: &mut Vm, a: Args) -> R<usize> {
    let text = file_name(vm, a)?;
    let name = vm.arg(a, 0);
    let loaded = vm.get(MODULES, name);
    if loaded.truthy() {
        return vm.ret(a, &[loaded]);
    }
    let package = lib::library("package").unwrap_or(NIL);
    let preload = vm.get_field(package, "preload");
    if !preload.is_table() || vm.get(preload, name) == NIL {
        let module = vm.library_module(name)?;
        if module != NIL {
            vm.put(MODULES, name, module)?;
            return vm.ret(a, &[module]);
        }
    }
    let loaders = vm.get_field(package, "loaders");
    if !loaders.is_table() {
        return Err(vm.error("'package.loaders' must be a table"));
    }
    let mut message = format!("module '{}' not found:", shown(&text)).into_bytes();
    let module = vm.holding(&[loaders, NIL], |vm, held| {
        for i in 1.. {
            vm.pay(1)?;
            let searcher = vm.t(loaders).get_int(i, vm.seed);
            if searcher == NIL {
                break;
            }
            let found = vm.invoke(searcher, &[name])?;
            if found.is_func() {
                vm.stack[held + 1] = found;
                return vm.load_module(name, found).map(Some);
            }
            vm.admit(message.len())?;
            vm.append(&mut message, found);
        }
        Ok(None)
    })?;
    match module {
        Some(module) => vm.ret(a, &[module]),
        None => Err(vm.error(message)),
    }
}

/// `module(name, ...)`: the globals of the function that calls it become the module's table.
fn module(vm: &mut Vm, a: Args) -> R<usize> {
    let name = vm.check_str(a, 0)?;
    vm.pay(1 + vm.str_len(name) / BYTES)?;
    let table = vm.module(name, Site::NONE)?;
    if let Some(f) = vm.innermost() {
        vm.funcs[f.at()].env = table.at() as u32;
    }
    for i in 1..a.n {
        vm.invoke(vm.arg(a, i), &[table])?;
    }
    Ok(0)
}
