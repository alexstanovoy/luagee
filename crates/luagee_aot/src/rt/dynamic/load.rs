//! Finds sources and makes functions of them, as the interpreter's library does.

use luagee::aot::{Tree, chunk_id, module_name, parse, shown};
use luagee::{Error, Keys, Limit, Limits, Lua, ModuleName};

use super::super::call::{Args, Entry};
use super::super::error::{R, Thrown};
use super::super::fuel::BYTES;
use super::super::lib::{self, LOADED as MODULES, LOADERS};
use super::super::share::Shared;
use super::super::{Func, GLOBALS, NIL, Site, Text, UserData, Value, Vm};
use super::compile::compile;
use super::{Fault, Loaded, Loader, run};

/// So many bytes of source are read for one unit of fuel.
const SOURCE: usize = 4;

/// How large the unit of a source gets: most instructions take no more than half of what the part of the tree they are
/// made of is counted as. Functions, loops and the ends of assignments have more to them than is written there.
fn estimate(source: &[u8], tree: &Tree) -> usize {
    let count = |word: &[u8]| source.windows(word.len()).filter(|w| *w == word).count();
    tree.size / 2 + 128 * (count(b"function") + count(b"for")) + 64 * count(b"=")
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
pub(super) fn load(vm: &mut Vm, source: &[u8], name: Value) -> R<Loaded> {
    let shown = chunk_id(vm.bytes(name, &mut [0; 8]));
    if let Err(fault) = check(vm, source, &shown)? {
        return Ok(Err(fault));
    }
    // The interpreter took the source, so all that can be wrong with it is that its tree has no room any more.
    let limits = vm.x.limits.with_memory(vm.memory_left());
    let Ok(tree) = parse(source, &limits) else {
        return Err(vm.out_of_memory());
    };
    let slot = vm.x.loads.next();
    let both = tree.size.saturating_add(estimate(source, &tree));
    let unit = vm.passing(both, |vm| Ok(compile(vm, slot, name, shown, tree)))?;
    let (size, unit) = (unit.size(), Shared::new(unit));
    let value = vm.new_user(0, UserData::Unit(Shared::clone(&unit)), size)?;
    vm.x.loads.add(unit);
    let globals = vm.environment().at() as u32;
    let f = run::function(value, slot, 0, Vec::new(), globals);
    Ok(Ok(vm.new_func(f)))
}

/// The same for the program, which pays for it.
fn load_paid(vm: &mut Vm, source: &[u8], name: Value) -> R<Result<Value, String>> {
    vm.pay(1 + source.len() / SOURCE)?;
    let loaded = load(vm, source, name)?;
    Ok(loaded.map_err(|fault| fault.message))
}

/// Has the interpreter compile a source. It counts what it is given over the program's whole life, and has the memory
/// that is left, besides what it holds already.
fn check(vm: &mut Vm, source: &[u8], shown: &str) -> R<Result<(), Fault>> {
    let room = vm.memory_left().saturating_add(vm.x.loads.interpreter_size);
    let limits = vm.x.limits.with_memory(room.max(Limits::MIN_MEMORY));
    let mut interpreter = match vm.x.loads.interpreter.take() {
        Some(interpreter) => interpreter,
        None => {
            let keys = Keys {
                hash: [0; 2],
                random: 0,
            };
            // It runs nothing, so it needs no library.
            let made = Lua::new_empty(limits, keys);
            Box::new(made.map_err(|error| refused(vm, &error))?)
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
        Err(error) => Err(refused(vm, &error)),
    }
}

/// What the interpreter ended with: a limit of its own is one of the program's.
fn refused(vm: &mut Vm, error: &Error) -> Thrown {
    match error {
        Error::Limit(limit) => vm.end(*limit),
        error => vm.error(error.to_string()),
    }
}

/// What a name leads to.
enum Found {
    /// A function that was compiled.
    Compiled(Value),
    Source(Vec<u8>),
}

/// Looks for a file: among those that were compiled, then where the host or the process keeps them. Else the reason
/// is given that there is none. What was compiled is part of the program, as its functions are: nobody's loader is
/// asked for it, and it counts against no limit on what is loaded.
fn find(vm: &mut Vm, name: &[u8], as_module: bool) -> Result<Found, String> {
    let program = vm.x.program;
    if as_module && vm.is_watching() {
        let slashed = |b: &u8| if *b == b'.' { b'/' } else { *b };
        let mut modules = program.modules.iter();
        let own = modules.find(|(module, _)| module.iter().map(slashed).eq(name.iter().copied()));
        if let Some((_, f)) = own {
            let (function, globals) = (Value::func(*f), vm.environment());
            if globals == GLOBALS {
                return Ok(Found::Compiled(function));
            }
            // Its compiled code is for the program's own globals.
            let own = &vm.funcs[function.at()];
            let mut other = Func::new(own.entry, own.quick, own.proto);
            (other.env, other.fresh) = (globals.at() as u32, true);
            return Ok(Found::Compiled(vm.new_func(other)));
        }
    }
    let compiled = program.files.iter().find(|f| f.name.as_bytes() == name);
    if let Some(file) = compiled {
        let mut f = Func::new(file.entry, file.quick, file.proto);
        f.env = vm.environment().at() as u32;
        // The compiled code of a file that is watched is for where the program itself runs it.
        f.fresh = vm.is_watching();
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
        Found::Source(source) => vm.passing(source.capacity(), |vm| {
            let name = [b"@", name].concat();
            vm.check_length(name.len())?;
            let name = vm.str(&name);
            load_paid(vm, &source, name)
        }),
    }
}

/// A name's text, which is paid for. One too long for any file is cut where it is just that: messages show less of it.
fn file_name(vm: &mut Vm, a: Args) -> R<Vec<u8>> {
    let name = vm.check_str(a, 0)?;
    let len = vm.str_len(name);
    vm.pay(1 + len / BYTES)?;
    let name = vm.slice(name, 0, len.min(ModuleName::MAX_LENGTH + 1))?;
    vm.text(name)
}

fn not_loaded(vm: &mut Vm, name: &[u8], message: &str) -> Thrown {
    let name = shown(name);
    vm.error(format!("error loading module '{name}':\n\t{message}"))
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
        let name = if given.is_func() {
            if let Err(error) = read(vm, given, source)? {
                return vm.ret_many(a, &[NIL, error]);
            }
            name.unwrap_or_else(|| vm.str(b"=(load)"))
        } else if given.is_str() || given.is_num() {
            let text = vm.check_str(a, 0)?;
            if vm.str_len(text) > most {
                return Err(vm.end(Limit::ModuleSize));
            }
            vm.add_value(source, text)?;
            name.unwrap_or(text)
        } else {
            return Err(vm.type_error(a, 0, "function"));
        };
        let loaded = load_paid(vm, source, name)?;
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
fn read(vm: &mut Vm, reader: Value, source: &mut Text) -> R<Result<(), Value>> {
    loop {
        let piece = match vm.nested_quick(reader, &[]) {
            Ok(piece) => piece,
            Err(thrown) => return vm.caught(thrown).map(Err),
        };
        let piece = match piece {
            NIL => return Ok(Ok(())),
            _ if piece.is_num() => vm.num_str(piece.f()),
            _ if piece.is_str() => piece,
            _ => {
                let place = vm.place_of_caller();
                let message = [&place[..], b"reader function must return a string"].concat();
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
        // A piece costs something, however short it is: there may be no end of them.
        vm.pay(1 + more / SOURCE)?;
        vm.add_value(source, piece)?;
    }
}

fn load_file(vm: &mut Vm, a: Args) -> R<usize> {
    if vm.arg(a, 0) == NIL {
        let message = "cannot open stdin: stdin is unavailable in sandbox".to_owned();
        return function_or_message(vm, a, Err(message));
    }
    let name = file_name(vm, a)?;
    let found = find(vm, &name, false)
        .map_err(|reason| format!("cannot open '{}': {reason}", shown(&name)));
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
    let found = match find(vm, &path, true) {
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
    if loaded.truthy() && loaded != lib::LOADING {
        return vm.ret(a, &[loaded]);
    }
    let package = lib::library("package").unwrap_or(NIL);
    let preload = vm.get_field(package, "preload");
    if !preload.is_table() || vm.get(preload, name) == NIL {
        let module = vm.library_module(name)?;
        if module != NIL {
            vm.put_any(MODULES, name, module)?;
            return vm.ret(a, &[module]);
        }
    }
    let loaders = vm.get_field(package, "loaders");
    if !loaders.is_table() {
        return Err(vm.error("'package.loaders' must be a table"));
    }
    let module = vm.holding(&[loaders, NIL], |vm, held| {
        let found = vm.with_text(|vm, message| {
            let missing = format!("module '{}' not found:", shown(&text));
            vm.add(message, missing.as_bytes())?;
            for i in 1.. {
                vm.pay(1_u64)?;
                let searcher = vm.t(loaders).get_int(i, vm.seed);
                if searcher == NIL {
                    break;
                }
                let found = vm.invoke(searcher, &[name])?;
                if found.is_func() {
                    return Ok(found);
                }
                vm.add_value(message, found)?;
            }
            Err(vm.error(&message[..]))
        })?;
        vm.stack[held + 1] = found;
        vm.load_module(name, found)
    })?;
    vm.ret(a, &[module])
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

#[cfg(test)]
mod tests {
    use super::super::super::{HOLLOW, Vm};
    use super::{compile, estimate, parse};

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
            let tree = parse(source.as_bytes(), &vm.x.limits);
            let tree = tree.unwrap_or_else(|(line, message)| panic!("{line}: {message}"));
            let (most, name) = (estimate(source.as_bytes(), &tree), vm.str(b"=name"));
            let unit = compile(&mut vm, 0, name, "name".to_owned(), tree);
            assert!(
                unit.size() <= most,
                "{} of {most}: {source:.40}",
                unit.size()
            );
        }
    }
}
