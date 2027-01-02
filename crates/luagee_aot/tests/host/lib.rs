//! A host's tests, in a project that `tests/host.rs` makes around them: they drive the program compiled from
//! `scripts/`, and with the feature `interpreter` the same scripts on the interpreter. Only the import tells which.
#![forbid(unsafe_code)]
#![cfg(test)]

#[cfg(feature = "interpreter")]
use luagee as engine;
#[cfg(not(feature = "interpreter"))]
use luagee_aot_rt::host as engine;
#[cfg(not(feature = "interpreter"))]
mod loaders;
#[cfg(not(feature = "interpreter"))]
mod objects;
#[cfg(feature = "open")]
mod plain;
#[cfg(feature = "open")]
mod lone;
#[cfg(not(feature = "interpreter"))]
mod program;
#[cfg(not(feature = "interpreter"))]
mod traces;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use engine::{
    Args, Error, GcStress, HostFunction, Keys, Limit, Limits, Lua, LuaError, MAX_OBSERVED_TABLES,
    MathMode, TableId, Value, Vm,
};

/// The name and the text of a script.
type Script = (&'static str, &'static str);

macro_rules! scripts {
    ($($constant:ident $name:literal),*) => {
        $(const $constant: Script = ($name, include_str!(concat!("scripts/", $name, ".lua")));)*
    };
}

scripts!(
    ALIKE "alike",
    ALONE "alone",
    ARGUMENTS "arguments",
    CALLBACKS "callbacks",
    CHANGING "changing",
    DEEP "deep",
    DROPPING "dropping",
    ENDS "ends",
    FLEETING "fleeting",
    GREETING "greeting",
    HOARDING "hoarding",
    HOOKS "hooks",
    LISTED "listed",
    LOADS "loads",
    MARK "mark",
    MEMORY "memory",
    MIRROR "mirror",
    MODULES "modules",
    NAN "nan",
    PASSING "passing",
    OBJECTS "objects",
    OUTPUT "output",
    PASSED "passed",
    POWERS "powers",
    RANDOM "random",
    REPLACED "replaced",
    SANDBOX "sandbox",
    SETTINGS "settings",
    SHADOWED "shadowed",
    TABLES "tables",
    TEXTS "texts",
    TRACES "traces",
    USERDATA "userdata",
    WORK "work"
);
#[cfg(feature = "counts")]
scripts!(ENDLESS "endless");
#[cfg(not(feature = "interpreter"))]
scripts!(
    FAILING "failing",
    GUARDED "guarded",
    LINES "lines",
    LISTS "lists",
    MAKING "making"
);
#[cfg(feature = "open")]
scripts!(NESTED "nested", SIGNS "signs", STEPS "steps", WALKS "walks");
#[cfg(any(feature = "interpreter", feature = "open"))]
scripts!(
    DEEPEST "deepest",
    NAMES "names",
    PARTLY "partly",
    REFUSING "refusing",
    VARIED "varied",
    WAITING "waiting"
);

const HASHES: [[u64; 2]; 2] = [[0, 0], [0x1234_5678_9abc_def0, 0xfedc_ba98_7654_3210]];

/// What the host keeps of a program: the functions it was given, by name.
type Subscribed = Arc<Mutex<HashMap<String, Value>>>;

struct World {
    lua: Lua,
    subscribed: Subscribed,
    nan_bits: Arc<Mutex<u64>>,
}

#[cfg(feature = "interpreter")]
fn interpreter(limits: Limits, keys: Keys, program: &str) -> Lua {
    let mut lua = Lua::new(limits, keys).expect("an interpreter");
    let modules = match program {
        "loaders" => concat!(env!("CARGO_MANIFEST_DIR"), "/src"),
        "lone" => concat!(env!("CARGO_MANIFEST_DIR"), "/src/lone"),
        _ => concat!(env!("CARGO_MANIFEST_DIR"), "/src/scripts"),
    };
    lua.set_loader(engine::FolderLoader::new(modules.as_ref(), 1 << 20).expect("the modules"));
    lua
}

#[cfg(not(feature = "interpreter"))]
fn interpreter(limits: Limits, keys: Keys, program: &str) -> Lua {
    let program = match program {
        "loaders" => &loaders::PROGRAM,
        "objects" => &objects::PROGRAM,
        "traces" => &traces::PROGRAM,
        #[cfg(feature = "open")]
        "plain" => &plain::PROGRAM,
        #[cfg(feature = "open")]
        "lone" => &lone::PROGRAM,
        _ => &program::PROGRAM,
    };
    Lua::open(program, limits, keys)
}

impl World {
    fn open(limits: Limits, hash: [u64; 2]) -> World {
        World::over("program", limits, hash)
    }

    fn over(program: &str, limits: Limits, hash: [u64; 2]) -> World {
        World::of(interpreter(limits, Keys { hash, random: 7 }, program))
    }

    fn of(mut lua: Lua) -> World {
        let subscribed = Subscribed::default();
        let nan_bits = Arc::new(Mutex::new(f64::NAN.to_bits()));
        for (name, function) in functions(&subscribed, &nan_bits) {
            let function = lua.function(name, function).expect("a function");
            lua.set_global(name, function).expect("a global");
        }
        open_points(&mut lua).expect("the points");
        open_mirror(&mut lua, &subscribed).expect("the mirror");
        World { lua, subscribed, nan_bits }
    }

    fn exec(&mut self, (name, text): (&str, &str), args: &[Value]) -> Result<Vec<Value>, Error> {
        let chunk = self.lua.load(name, text.as_bytes())?;
        self.lua.call(chunk, args)
    }

    /// Runs a new instance of a script, with globals of its own: those it does not set are the program's.
    fn instance(&mut self, (name, text): Script) -> TableId {
        let chunk = self.lua.load(name, text.as_bytes()).expect("the chunk");
        let own = own_globals(&mut self.lua.vm()).expect("globals");
        self.lua.set_env(chunk, own).expect("set");
        self.lua.call(chunk, &[]).expect("the chunk runs");
        own
    }

    /// Calls a function of an instance.
    fn hook(&mut self, own: TableId, name: &str, args: &[Value]) -> Result<Vec<Value>, Error> {
        let function = self.lua.vm().raw_get_field(own, name.as_bytes()).expect("a hook");
        self.lua.call(function, args)
    }

    fn text(&self, value: Value) -> String {
        String::from_utf8_lossy(self.lua.bytes(value).expect("a string")).into_owned()
    }

    fn subscribed(&self, name: &str) -> Value {
        self.subscribed.lock().expect("the functions")[name]
    }
}

/// Runs a test on a thread with the stack its limits ask for.
fn on_its_stack(limits: Limits, test: impl FnOnce() + Send) {
    #[cfg(feature = "interpreter")]
    let stack = { let _ = limits; 8 << 20 };
    #[cfg(not(feature = "interpreter"))]
    let stack = engine::stack_size(&limits);
    std::thread::scope(|scope| {
        let ended = std::thread::Builder::new().stack_size(stack).spawn_scoped(scope, test).expect("a thread").join();
        if let Err(panic) = ended {
            std::panic::resume_unwind(panic);
        }
    });
}

fn limits() -> Limits {
    Limits::DEFAULT.with_call_depth(200)
}

fn with(test: impl FnOnce(&mut World) + Send) {
    on_its_stack(limits(), || test(&mut World::open(limits(), HASHES[0])));
}

fn message(result: Result<Vec<Value>, Error>) -> String {
    match result {
        Err(Error::Runtime { message, .. }) => message,
        other => panic!("a runtime error was expected, not {other:?}"),
    }
}

/// Calls a function, and keeps its error to itself or catches its panic: that is told. (The interpreter does not go on
/// after one.)
fn panics(vm: &mut Vm, function: Value) -> bool {
    let call = std::panic::AssertUnwindSafe(|| vm.call(function, &[]).is_ok());
    std::panic::catch_unwind(call).is_err()
}

fn functions(subscribed: &Subscribed, nan_bits: &Arc<Mutex<u64>>) -> [(&'static str, HostFunction); 14] {
    let (kept, called, given_nan) = (subscribed.clone(), subscribed.clone(), nan_bits.clone());
    [
        ("Double", Arc::new(|vm, args| {
            let n = vm.check_number(args, 0)?;
            vm.results(&[Value::Number(n * 2.0)])
        })),
        ("GiveNan", Arc::new(move |vm, _| {
            let bits = *given_nan.lock().expect("nan bits");
            vm.results(&[Value::Number(f64::from_bits(bits))])
        })),
        ("Shout", Arc::new(|vm, args| {
            let text = vm.check_string(args, 0)?;
            let times = vm.opt_integer(args, 1, 1)?;
            let loud = vm.bytes(Value::String(text)).unwrap_or_default().to_ascii_uppercase();
            let loud = vm.new_string(&loud.repeat(usize::try_from(times).unwrap_or(0)))?;
            vm.results(&[loud])
        })),
        ("List", Arc::new(|vm, args| {
            let table = vm.check_table(args, 0)?;
            let text = listed(vm, table)?;
            let text = vm.new_string(text.as_bytes())?;
            vm.results(&[text])
        })),
        ("Refuse", Arc::new(|vm, args| {
            let text = vm.opt_string(args, 0)?.map(Value::String);
            let what = text.and_then(|text| vm.bytes(text)).unwrap_or_default();
            let refused = [b"refused: ", what].concat();
            Err(vm.error(refused))
        })),
        ("Attempt", Arc::new(|vm, args| {
            let failed = panics(vm, vm.arg(args, 0));
            vm.results(&[Value::Boolean(failed)])
        })),
        ("After", Arc::new(|vm, args| {
            panics(vm, vm.arg(args, 0));
            let given = vm.call(vm.arg(args, 1), &[])?;
            vm.results(&given)
        })),
        ("Instead", Arc::new(|vm, args| {
            panics(vm, vm.arg(args, 0));
            Err(vm.error("its own"))
        })),
        ("Fail", Arc::new(|_, _| panic!("it fails"))),
        ("Make", Arc::new(|_, _| Ok(0))),
        ("Folder", Arc::new(|vm, _| vm.new_string(b"scripts").and_then(|folder| vm.results(&[folder])))),
        ("Charge", Arc::new(|vm, args| {
            let fuel = vm.check_integer(args, 0)?;
            vm.charge_fuel(fuel.unsigned_abs())?;
            Ok(0)
        })),
        ("Subscribe", Arc::new(move |vm, args| {
            let name = vm.check_string(args, 0)?;
            let name = String::from_utf8_lossy(vm.bytes(Value::String(name)).unwrap_or_default()).into_owned();
            let function = vm.arg(args, 1);
            vm.pin(function)?;
            kept.lock().expect("the functions").insert(name, function);
            Ok(0)
        })),
        ("Call", Arc::new(move |vm, args| {
            let name = vm.check_string(args, 0)?;
            let name = String::from_utf8_lossy(vm.bytes(Value::String(name)).unwrap_or_default()).into_owned();
            let function = called.lock().expect("the functions")[&name];
            let given = vm.arg(args, 1);
            let results = vm.call(function, &[given])?;
            vm.results(&results)
        })),
    ]
}

/// A value of the host behind the program's objects.
#[derive(Clone, Copy)]
struct Point {
    x: f64,
    y: f64,
}

/// The keys and values of a table in the order the host sees them; `...` stands for another table.
fn listed(vm: &mut Vm, table: TableId) -> Result<String, LuaError> {
    let (mut entries, mut key) = (Vec::new(), Value::Nil);
    while let Some((next, value)) = vm.raw_next(table, key)? {
        let [key_text, value_text] = [next, value].map(|value| match value {
            Value::Number(n) => n.to_string(),
            Value::Boolean(b) => b.to_string(),
            Value::String(_) => String::from_utf8_lossy(vm.bytes(value).unwrap_or_default()).into_owned(),
            _ => "...".to_owned(),
        });
        entries.push(format!("{key_text}={value_text}"));
        key = next;
    }
    Ok(entries.join(" "))
}

fn point(vm: &mut Vm, args: Args, i: usize) -> Result<Point, LuaError> {
    let value = vm.arg(args, i);
    let found = vm.userdata_ref::<Point>(value).copied();
    found.ok_or_else(|| vm.arg_error(args, i, "Point expected"))
}

fn open_points(lua: &mut Lua) -> Result<(), LuaError> {
    let vm = &mut lua.vm();
    let (methods, meta) = (vm.new_table()?, vm.new_table()?);
    vm.pin(Value::Table(meta))?;
    let length: HostFunction = Arc::new(|vm, args| {
        let Point { x, y } = point(vm, args, 0)?;
        vm.results(&[Value::Number(x.hypot(y))])
    });
    let moves: HostFunction = Arc::new(|vm, args| {
        let (x, y) = (vm.check_number(args, 1)?, vm.check_number(args, 2)?);
        let object = vm.arg(args, 0);
        let Some(moved) = vm.userdata_mut::<Point>(object) else {
            return Err(vm.arg_error(args, 0, "Point expected"));
        };
        (moved.x, moved.y) = (moved.x + x, moved.y + y);
        Ok(0)
    });
    for (name, function) in [("Length", length), ("Move", moves)] {
        let function = vm.new_function(name, function)?;
        vm.raw_set_field(methods, name.as_bytes(), function)?;
    }
    let make = move |vm: &mut Vm, point: Point| {
        let object = vm.userdata(point, Some(meta), 16)?;
        vm.results(&[object])
    };
    let index: HostFunction = Arc::new(move |vm, args| {
        let Point { x, y } = point(vm, args, 0)?;
        let key = vm.arg(args, 1);
        let found = match vm.bytes(key) {
            Some(b"x") => Value::Number(x),
            Some(b"y") => Value::Number(y),
            _ => vm.raw_get(methods, key)?,
        };
        vm.results(&[found])
    });
    let add: HostFunction = Arc::new(move |vm, args| {
        let (a, b) = (point(vm, args, 0)?, point(vm, args, 1)?);
        make(vm, Point { x: a.x + b.x, y: a.y + b.y })
    });
    let equal: HostFunction = Arc::new(|vm, args| {
        let (a, b) = (point(vm, args, 0)?, point(vm, args, 1)?);
        vm.results(&[Value::Boolean(a.x == b.x && a.y == b.y)])
    });
    let shown: HostFunction = Arc::new(|vm, args| {
        let Point { x, y } = point(vm, args, 0)?;
        let text = vm.new_string(format!("({x}, {y})").as_bytes())?;
        vm.results(&[text])
    });
    let set: HostFunction = Arc::new(|vm, args| {
        let (object, key, value) = (vm.arg(args, 0), vm.arg(args, 1), vm.check_number(args, 2)?);
        let across = vm.bytes(key) == Some(b"x");
        let Some(point) = vm.userdata_mut::<Point>(object) else {
            return Err(vm.arg_error(args, 0, "Point expected"));
        };
        *(if across { &mut point.x } else { &mut point.y }) = value;
        Ok(0)
    });
    let less: HostFunction = Arc::new(|vm, args| {
        let (a, b) = (point(vm, args, 0)?, point(vm, args, 1)?);
        vm.results(&[Value::Boolean(a.x.hypot(a.y) < b.x.hypot(b.y))])
    });
    let at_most: HostFunction = Arc::new(|vm, args| {
        let (a, b) = (point(vm, args, 0)?, point(vm, args, 1)?);
        vm.results(&[Value::Boolean(a.x.hypot(a.y) <= b.x.hypot(b.y))])
    });
    let minus: HostFunction = Arc::new(move |vm, args| {
        let Point { x, y } = point(vm, args, 0)?;
        make(vm, Point { x: -x, y: -y })
    });
    let scaled: HostFunction = Arc::new(move |vm, args| {
        let (Point { x, y }, by) = (point(vm, args, 0)?, vm.check_number(args, 1)?);
        make(vm, Point { x: x * by, y: y * by })
    });
    let size: HostFunction = Arc::new(|vm, _| vm.results(&[Value::Number(2.0)]));
    let joined: HostFunction = Arc::new(|vm, args| {
        let mut text = Vec::new();
        for i in 0..2 {
            let value = vm.arg(args, i);
            match vm.userdata_ref::<Point>(value).copied() {
                Some(Point { x, y }) => text.extend(format!("({x}, {y})").bytes()),
                None => text.extend(vm.bytes(value).unwrap_or_default()),
            }
        }
        let text = vm.new_string(&text)?;
        vm.results(&[text])
    });
    let events = [
        ("__index", index),
        ("__newindex", set),
        ("__add", add),
        ("__unm", minus),
        ("__eq", equal),
        ("__lt", less),
        ("__le", at_most),
        ("__concat", joined),
        ("__len", size),
        ("__call", scaled),
        ("__tostring", shown),
    ];
    for (event, function) in events {
        let function = vm.new_function(event, function)?;
        vm.raw_set_field(meta, event.as_bytes(), function)?;
    }
    // The methods are held by nothing the collector sees.
    vm.pin(Value::Table(methods))?;
    let new: HostFunction = Arc::new(move |vm, args| {
        let (x, y) = (vm.check_number(args, 0)?, vm.check_number(args, 1)?);
        make(vm, Point { x, y })
    });
    let new = vm.new_function("Point", new)?;
    let globals = vm.globals();
    vm.raw_set_field(globals, b"Point", new)
}

/// An object whose every field is what the program's function `mirror` makes of its name.
fn open_mirror(lua: &mut Lua, subscribed: &Subscribed) -> Result<(), LuaError> {
    let vm = &mut lua.vm();
    let subscribed = subscribed.clone();
    let index: HostFunction = Arc::new(move |vm, args| {
        let mirror = subscribed.lock().expect("the functions")["mirror"];
        let key = vm.arg(args, 1);
        let given = vm.call(mirror, &[key])?;
        vm.results(&given)
    });
    let (meta, index) = (vm.new_table()?, vm.new_function("__index", index)?);
    vm.raw_set_field(meta, b"__index", index)?;
    let object = vm.userdata((), Some(meta), 16)?;
    let globals = vm.globals();
    vm.raw_set_field(globals, b"Mirror", object)
}

/// The files that `require` and `dofile` of a host with loaders of its own know, by their paths: in a closed program those
/// that it names.
#[cfg(not(any(feature = "interpreter", feature = "open")))]
const PARTS: [Script; 1] = [("scripts/part", include_str!("scripts/part.lua"))];
#[cfg(any(feature = "interpreter", feature = "open"))]
const PARTS: [Script; 4] = [
    ("scripts/part", include_str!("scripts/part.lua")),
    ("scripts/sub_alpha", include_str!("scripts/sub_alpha.lua")),
    ("scripts/sub_beta", include_str!("scripts/sub_beta.lua")),
    // No program was compiled with this one, which is the same under a name as long.
    ("scripts/cub_alpha", include_str!("scripts/sub_alpha.lua")),
];
/// Those that only a loader has when the program runs.
#[cfg(any(feature = "interpreter", feature = "open"))]
const LATER: [Script; 2] =
    [("scripts/sub_new", "return { name = 'new' }"), ("scripts/apart", "return { name = 'apart' }")];

/// The host's own `require` and `dofile`. `prepares`: it loads all files at once, makes a new function of one each time it is
/// to run and keeps what modules give; else the library does all that.
fn open_loaders(lua: &mut Lua, prepares: bool) -> Result<(), Error> {
    let mut chunks = HashMap::new();
    for (path, text) in PARTS.into_iter().filter(|_| prepares) {
        let chunk = lua.load(path, text.as_bytes())?;
        lua.pin(chunk)?;
        chunks.insert(path.to_owned(), chunk);
    }
    let (chunks, modules) = (Arc::new(chunks), Arc::new(Mutex::new(HashMap::new())));
    for global in ["require", "dofile"] {
        let library = lua.global(global)?;
        lua.pin(library)?;
        let (chunks, modules) = (chunks.clone(), modules.clone());
        let own: HostFunction = Arc::new(move |vm, args| {
            let name = vm.arg(args, 0);
            let path = String::from_utf8_lossy(vm.bytes(name).unwrap_or_default()).replace('.', "/");
            let Some(chunk) = chunks.get(&path) else {
                let given = vm.call(library, &[name])?;
                return vm.results(&given);
            };
            let known = modules.lock().expect("the modules").get(&path).copied();
            if let Some(module) = known.filter(|_| global == "require") {
                return vm.results(&[module]);
            }
            let function = vm.instantiate_chunk(*chunk)?;
            let given = vm.call(function, &[name][..usize::from(global == "require")])?;
            if global == "require" {
                vm.pin(given[0])?;
                modules.lock().expect("the modules").insert(path, given[0]);
            }
            vm.results(&given)
        });
        let own = lua.function(global, own)?;
        lua.set_global(global, own)?;
    }
    Ok(())
}

/// Globals of its own for an instance of a chunk: what is not among them is looked for in the program's.
fn own_globals(vm: &mut Vm) -> Result<TableId, LuaError> {
    let (own, meta) = (vm.new_table()?, vm.new_table()?);
    let globals = Value::Table(vm.globals());
    vm.raw_set_field(meta, b"__index", globals)?;
    vm.set_metatable(own, Some(meta))?;
    vm.pin(Value::Table(own))?;
    Ok(own)
}

#[test]
fn a_chunk_takes_values_and_gives_values() {
    with(|world| {
        let who = world.lua.string(b"world").expect("a string");
        let given = world.exec(GREETING, &[who, Value::Number(2.0)]).expect("a greeting");
        assert_eq!(given.len(), 2);
        assert_eq!(world.text(given[0]), "hello world! hello world! ");
        assert_eq!(given[1], Value::Number(2.0));
    });
}

#[test]
fn an_error_says_where_it_was_raised() {
    with(|world| {
        let given = world.exec(GREETING, &[]);
        assert_eq!(message(given), "greeting:3: attempt to concatenate local 'who' (a nil value)");
    });
}

#[test]
fn instances_of_a_chunk_have_globals_of_their_own() {
    with(|world| {
        let bots = [world.instance(HOOKS), world.instance(HOOKS)];
        world.lua.collect().expect("collected");
        for now in 1..=3 {
            let given = world.hook(bots[0], "OnTick", &[Value::Number(f64::from(now))]).expect("a tick");
            assert_eq!(given, [Value::Nil, Value::Number(0.0), Value::Number(f64::from(now))]);
        }
        let first = world.hook(bots[1], "OnTick", &[Value::Number(9.0)]).expect("a tick");
        assert_eq!(first[2], Value::Number(1.0));
        let told = bots.map(|bot| world.hook(bot, "History", &[]).expect("told")[0]);
        assert_eq!(told.map(|told| world.text(told)), ["1,2,3", "9"]);
        assert_eq!(world.lua.global("ticks").expect("a global"), Value::Nil);
    });
}

#[test]
fn a_chunk_goes_on_with_the_globals_it_had() {
    with(|world| {
        let own = world.instance(ALONE);
        let chunk = world.lua.load(ALONE.0, ALONE.1.as_bytes()).expect("the chunk");
        world.lua.set_env(chunk, own).expect("set");
        assert_eq!(world.lua.call(chunk, &[]).expect("a count"), [Value::Number(2.0)]);
        assert_eq!(world.lua.global("state"), Ok(Value::Nil));
    });
}

#[test]
fn an_instance_is_made_again_from_a_chunk_already_loaded() {
    with(|world| {
        let chunk = world.lua.load(HOOKS.0, HOOKS.1.as_bytes()).expect("the chunk");
        world.lua.pin(chunk).expect("pinned");
        world.lua.collect().expect("collected");
        for _ in 0..2 {
            let vm = &mut world.lua.vm();
            let (instance, own) = (vm.instantiate_chunk(chunk).expect("an instance"), own_globals(vm).expect("globals"));
            world.lua.set_env(instance, own).expect("set");
            assert_eq!(world.lua.env(instance), Some(own));
            world.lua.call(instance, &[]).expect("the chunk runs");
            let given = world.hook(own, "OnTick", &[Value::Number(1.0)]).expect("a tick");
            assert_eq!(given[2], Value::Number(1.0));
        }
    });
}

#[test]
fn a_hook_reads_objects_the_host_made_of_tables() {
    with(|world| {
        let own = world.instance(HOOKS);
        let unit = {
            let vm = &mut world.lua.vm();
            let unit = vm.new_table().expect("a table");
            let name: HostFunction = Arc::new(|vm, _| {
                let name = vm.new_string(b"axe")?;
                vm.results(&[name])
            });
            let health: HostFunction = Arc::new(|vm, _| vm.results(&[Value::Number(310.0)]));
            for (method, function) in [("GetName", name), ("GetHealth", health)] {
                let function = vm.new_function(method, function).expect("a function");
                vm.raw_set_field(unit, method.as_bytes(), function).expect("a field");
            }
            unit
        };
        let given = world.hook(own, "OnTick", &[Value::Number(1.0), Value::Table(unit)]).expect("a tick");
        assert_eq!(world.text(given[0]), "axe");
        assert_eq!(given[1..], [Value::Number(620.0), Value::Number(1.0)]);
    });
}

#[test]
fn a_hooks_error_has_its_own_place_and_names_what_was_missing() {
    with(|world| {
        let own = world.instance(HOOKS);
        let fly = world.lua.string(b"fly").expect("a string");
        assert_eq!(message(world.hook(own, "OnFail", &[fly])), "hooks:13: cannot fly");
        let options = world.lua.vm().new_table().expect("a table");
        let given = world.hook(own, "OnMissing", &[Value::Table(options)]);
        assert_eq!(message(given), "hooks:17: attempt to index field 'window' (a nil value)");
        let given = world.hook(own, "OnMissing", &[]);
        assert_eq!(message(given), "hooks:17: attempt to index local 'options' (a nil value)");
    });
}

#[test]
fn a_chunk_with_the_programs_globals_shares_them_with_the_host() {
    with(|world| {
        let mode = world.lua.string(b"fast").expect("a string");
        world.lua.set_global("Mode", mode).expect("a global");
        world.exec(SETTINGS, &[]).expect("the chunk runs");
        let reload = world.lua.global("Reload").expect("a function");
        assert_eq!(world.lua.call(reload, &[Value::Number(3.0)]).expect("a version"), [Value::Number(4.0)]);
        assert_eq!(world.lua.global("Version"), Ok(Value::Number(4.0)));
        let shown = world.lua.global("Shown").expect("a string");
        assert_eq!(world.text(shown), "fast 4");
    });
}

fn callbacks_work(world: &mut World) {
    let count = world.exec(CALLBACKS, &[]).expect("the chunk runs")[0];
    world.lua.pin(count).expect("pinned");
    world.lua.collect().expect("collected");
    let (add, fail, double, again) = (world.subscribed("add"), world.subscribed("fail"), world.subscribed("double"), world.subscribed("again"));
    for (n, sum) in [(5.0, 5.0), (6.5, 11.5)] {
        assert_eq!(world.lua.call(add, &[Value::Number(n)]).expect("a sum"), [Value::Number(sum)]);
    }
    assert_eq!(world.lua.call(count, &[]).expect("the count"), [Value::Number(11.5)]);
    assert_eq!(world.lua.call(double, &[Value::Number(4.0)]).expect("a number")[0], Value::Number(8.0));
    assert_eq!(world.lua.call(double, &[Value::Number(5.0)]).expect("a number")[0], Value::Number(10.0));
    let error = message(world.lua.call(fail, &[Value::Number(7.0)]));
    assert!(error.starts_with("table: ") || error.contains("table"), "{error}");
    let bottom = world.lua.call(again, &[Value::Number(20.0)]).expect("a result")[0];
    assert_eq!(world.text(bottom), "bottom");
    assert_eq!(world.lua.unpin(count), Ok(true));
    assert_eq!(world.lua.unpin(count), Ok(false));
}

#[test]
fn functions_handed_over_are_called_back_for_as_long_as_they_are_pinned() {
    with(callbacks_work);
}

#[test]
fn a_level_names_no_function_when_the_host_asks_for_its_environment() {
    with(|world| {
        world.exec(CALLBACKS, &[]).expect("the chunk runs");
        let environment = world.subscribed("environment");
        let text = world.lua.string(b"2").expect("a string");
        for level in [Value::Number(1.0), Value::Number(1.5), Value::Number(999.0), text] {
            let error = message(world.lua.call(environment, &[level]));
            assert!(error.contains("bad argument #1 to '?' (invalid level)"), "{level:?}: {error}");
        }
    });
}

#[test]
fn a_function_of_the_host_goes_when_its_value_is_collected() {
    with(|world| {
        let lua = &mut world.lua;
        let held = Arc::new(());
        // Each gives its own number, whatever was in its place before.
        let function = |lua: &mut Lua, number: f64| {
            let held = held.clone();
            let give: HostFunction = Arc::new(move |vm: &mut Vm, _: Args| {
                let _ = &held;
                vm.results(&[Value::Number(number)])
            });
            lua.function("give", give).expect("a function")
        };
        let pinned = function(lua, 0.0);
        lua.pin(pinned).expect("pinned");
        for round in 1..4 {
            for i in 0..100 {
                let number = f64::from(round * 100 + i);
                let made = function(lua, number);
                assert_eq!(lua.call(made, &[]), Ok(vec![Value::Number(number)]));
            }
            lua.collect().expect("collected");
            assert_eq!(Arc::strong_count(&held), 2, "the host's own, and the pinned one's");
            assert_eq!(lua.call(pinned, &[]), Ok(vec![Value::Number(0.0)]));
        }
        assert_eq!(lua.unpin(pinned), Ok(true));
        lua.collect().expect("collected");
        assert_eq!(Arc::strong_count(&held), 1);
    });
}

#[test]
fn texts_of_any_length_are_borrowed_together() {
    with(|world| {
        let lua = &mut world.lua;
        for round in 0..2 {
            let expected: Vec<String> = (0..2000).map(|i| "x".repeat(i % 3) + &(i * 7).to_string()).collect();
            let values: Vec<Value> =
                expected.iter().map(|text| lua.string(text.as_bytes()).expect("a string")).collect();
            let borrowed: Vec<&[u8]> = values.iter().map(|text| lua.bytes(*text).expect("its bytes")).collect();
            assert!(expected.iter().zip(&borrowed).all(|(text, bytes)| text.as_bytes() == *bytes), "{round}");
            assert_eq!(lua.bytes(Value::Number(1.0)), None);
            lua.collect().expect("collected");
        }
    });
}

#[test]
fn a_bad_argument_is_named_as_the_library_names_its_own() {
    with(|world| {
        let given = world.exec(ARGUMENTS, &[]).expect("the chunk runs");
        let expected = [
            "42",
            "bad argument #1 to 'Double' (number expected, got no value)",
            "bad argument #1 to 'Double' (number expected, got table)",
            "HEY",
            "HEYHEY",
            "bad argument #1 to 'Shout' (string expected, got function)",
            "bad argument #2 to 'Shout' (number expected, got string)",
            "refused: this",
            "attempt to call field 'Double' (a nil value)",
            // A call in tail position leaves nobody who knows the name.
            "bad argument #1 to '?' (number expected, got no value)",
        ];
        let said = world.text(given[0]);
        // Before each message is where the function was called.
        let said: Vec<&str> = said.lines().map(|line| line.split_once(": ").filter(|(place, _)| place.starts_with("arguments:")).map_or(line, |(_, rest)| rest)).collect();
        assert_eq!(said, expected);
    });
}

fn points_work(world: &mut World) {
    let given = world.exec(USERDATA, &[]).expect("the chunk runs");
    assert_eq!(given[..3], [Value::Number(10.0), Value::Number(6.0), Value::Number(13.0)]);
    assert_eq!([world.text(given[3]), world.text(given[4])], ["userdata", "(6, 13)"]);
    assert_eq!(given[5..], [Value::Boolean(true), Value::Boolean(true)]);
}

#[test]
fn objects_of_the_host_have_its_methods_and_operators() {
    with(points_work);
}

#[test]
fn a_program_given_nothing_but_the_hosts_own_uses_every_operator_of_its_objects() {
    on_its_stack(limits(), || {
        let given = World::over("objects", limits(), HASHES[0]).exec(OBJECTS, &[]).expect("the chunk runs");
        let failed: Vec<usize> = (0..given.len()).filter(|i| given[*i] != Value::Boolean(true)).map(|i| i + 1).collect();
        assert_eq!((given.len(), failed), (25, Vec::new()));
    });
}

#[test]
fn a_metamethod_of_the_host_that_calls_the_program_without_end_overflows_the_stack() {
    with(|world| {
        let given = world.exec(MIRROR, &[]).expect("the chunk runs");
        assert_eq!(given[..2], [Value::Number(1.0), Value::Boolean(false)]);
        assert!(world.text(given[2]).ends_with("stack overflow"), "{}", world.text(given[2]));
        assert!(matches!(given[3], Value::Number(n) if (20.0..=200.0).contains(&n)), "{:?}", given[3]);
    });
}

#[test]
fn the_host_lists_every_key_of_the_programs_tables() {
    with(|world| {
        let given = world.exec(LISTED, &[]).expect("the chunk runs");
        let given: Vec<String> = given.into_iter().map(|value| world.text(value)).collect();
        let lists = ["1=3 2=4 kind=pairs last=2", "1=6 inner=...", "", "name=late 2=4 3=9 4=16 5=25"];
        assert_eq!(given[..4], lists);
        assert_eq!(given[4..], ["pairs", "pairs"]);
        let shape = world.subscribed("shape");
        let Value::Table(shape) = world.lua.call(shape, &[Value::Number(3.0)]).expect("a table")[0] else {
            panic!("no table");
        };
        assert_eq!(listed(&mut world.lua.vm(), shape).expect("its entries"), "1=3 2=1.5 extra=true");
    });
}

fn tables_work(world: &mut World) {
    let function = world.exec(TABLES, &[]).expect("the chunk runs")[0];
    world.lua.pin(function).expect("pinned");
    let list = {
        let vm = &mut world.lua.vm();
        let list = vm.new_table().expect("a table");
        for i in 1..=4 {
            vm.raw_set_i(list, i, Value::Number(i as f64 * 1.5)).expect("an item");
        }
        vm.raw_set_field(list, b"count", Value::Number(4.0)).expect("a field");
        let last = vm.new_string(b"a string too long to lie in its value").expect("a string");
        vm.raw_set_field(list, b"last", last).expect("a field");
        list
    };
    let given = world.lua.call(function, &[Value::Table(list)]).expect("a table");
    let [Value::Table(made)] = given[..] else {
        panic!("a table was expected, not {given:?}");
    };
    let vm = &mut world.lua.vm();
    assert_eq!(vm.raw_get_field(made, b"list").expect("a field"), Value::Table(list));
    assert_eq!(vm.raw_get_field(made, b"mean").expect("a field"), Value::Number(3.75));
    assert_eq!((vm.table_len(made), vm.table_len(list)), (Some(1), Some(5)));
    assert_eq!(vm.raw_get_field(list, b"sum").expect("a field"), Value::Number(15.0));
    let fifth = vm.raw_get_i(list, 5).expect("an item");
    assert_eq!(vm.bytes(fifth), Some(&b"a string too long to lie in its value"[..]));
    let mut keys = Vec::new();
    let mut key = Value::Nil;
    while let Some((next, _)) = vm.raw_next(list, key).expect("a key of the table") {
        keys.push(vm.bytes(next).map_or_else(|| format!("{next:?}"), |text| String::from_utf8_lossy(text).into_owned()));
        key = next;
    }
    assert_eq!(keys, ["Number(1.0)", "Number(2.0)", "Number(3.0)", "Number(4.0)", "Number(5.0)", "count", "last", "sum"]);
}

#[test]
fn tables_go_both_ways_and_keep_their_order() {
    with(tables_work);
}

#[test]
fn everything_works_while_the_collector_runs_at_every_chance() {
    for stress in [GcStress::Incremental, GcStress::Full] {
        with(move |world| {
            world.lua.set_gc_stress(stress);
            callbacks_work(world);
            points_work(world);
            tables_work(world);
        });
    }
}

#[test]
fn modules_run_once_for_each_interpreter() {
    with(|world| {
        for _ in 0..2 {
            let given = world.exec(MODULES, &[]).expect("the chunk runs");
            assert_eq!(given, [Value::Number(12.0), Value::Boolean(true), Value::Boolean(true)]);
        }
    });
}

#[test]
fn a_file_the_program_runs_itself_shares_the_programs_globals() {
    with(|world| {
        let own = world.instance(HOOKS);
        let given = world.exec(LOADS, &[]).expect("the chunk runs");
        assert_eq!([given[0], given[2]], [Value::Number(1.0), Value::Number(1.0)]);
        assert_eq!(world.text(given[1]), "5");
        let given = world.hook(own, "OnTick", &[Value::Number(6.0)]).expect("a tick");
        assert_eq!(given[2], Value::Number(1.0));
    });
}

#[test]
fn print_goes_to_the_hosts_sink() {
    with(|world| {
        let printed = Arc::new(Mutex::new(Vec::new()));
        let sink = printed.clone();
        world.lua.set_print(Box::new(move |text| sink.lock().expect("the sink").extend_from_slice(text)));
        world.exec(OUTPUT, &[]).expect("the chunk runs");
        assert_eq!(String::from_utf8_lossy(&printed.lock().expect("the sink")), "a\t1\tnil\ttrue\n\nxxx\n");
    });
}

#[test]
fn random_numbers_follow_from_the_hosts_key_alone() {
    let drawn: Vec<String> = HASHES
        .iter()
        .map(|hash| {
            let mut drawn = String::new();
            on_its_stack(limits(), || {
                let mut world = World::open(limits(), *hash);
                let given = world.exec(RANDOM, &[]).expect("numbers");
                drawn = world.text(given[0]);
            });
            drawn
        })
        .collect();
    assert_eq!(drawn, [DRAWN; 2]);
}

/// The first numbers of key 7, on every machine and either engine.
const DRAWN: &str = "701 279 840 982 991 873";

#[test]
fn calls_nest_as_deep_as_the_limits_let_them() {
    with(|world| {
        let given = world.exec(DEEP, &[Value::Number(150.0)]).expect("a depth");
        assert_eq!(given, [Value::Boolean(true), Value::Number(150.0)]);
        let given = world.exec(DEEP, &[Value::Number(250.0)]).expect("an error it caught");
        assert_eq!(given[0], Value::Boolean(false));
        assert_eq!(world.text(given[1]), "stack overflow");
    });
}

#[test]
fn new_limits_hold_from_the_next_call() {
    with(|world| {
        world.lua.set_limits(limits().with_call_depth(100)).expect("limits");
        assert_eq!(world.lua.limits().call_depth, 100);
        let given = world.exec(DEEP, &[Value::Number(150.0)]).expect("an error it caught");
        assert_eq!(given[0], Value::Boolean(false));
        world.lua.set_limits(limits()).expect("limits");
        let given = world.exec(DEEP, &[Value::Number(150.0)]).expect("a depth");
        assert_eq!(given, [Value::Boolean(true), Value::Number(150.0)]);
        let refused = world.lua.set_limits(limits().with_memory(1)).expect_err("no memory");
        assert!(matches!(refused, Error::InvalidLimits(_)), "{refused:?}");
    });
}

#[test]
fn the_limits_choose_the_math_mode() {
    use engine::number::by_mode;
    with(|world| {
        for mode in [MathMode::Native, MathMode::Deterministic] {
            world.lua.set_limits(limits().with_math_mode(mode)).expect("limits");
            for x in [0.5, 1.1, 7.3, 1e-9] {
                let given = world.exec(POWERS, &[Value::Number(x)]).expect("the chunk runs");
                let expected = [by_mode::pow(mode, x, 1.5), by_mode::exp(mode, x), by_mode::atan2(mode, x, 3.0), x * x];
                assert_eq!(given, expected.map(Value::Number), "{mode:?}");
            }
        }
    });
}

/// Little memory, and more fuel than it takes to fill it.
fn with_little_memory(test: impl FnOnce(&mut World) + Send) {
    let limits = limits().with_memory(4 << 20).with_fuel_per_call(1 << 40).with_fuel_per_tick(1 << 40);
    on_its_stack(limits, || test(&mut World::open(limits, HASHES[0])));
}

impl World {
    /// A call of the script about memory.
    fn make(&mut self, what: &str, amount: Value) -> Result<Vec<Value>, Error> {
        // To load a chunk may collect what nobody holds.
        let chunk = self.lua.load(MEMORY.0, MEMORY.1.as_bytes())?;
        let what = self.lua.string(what.as_bytes())?;
        self.lua.call(chunk, &[what, amount])
    }
}

#[test]
fn the_garbage_of_many_calls_is_collected_when_memory_is_short() {
    with_little_memory(|world| {
        for _ in 0..50 {
            assert_eq!(world.make("churn", Value::Number(20_000.0)), Ok(vec![Value::Boolean(true)]));
            // No loop, and no other place of its own where it could be collected.
            assert_eq!(world.make("text", Value::Number(1e6)), Ok(vec![Value::Number(1e6)]));
        }
        assert!(world.lua.memory() < 5 << 20, "{}", world.lua.memory());
    });
}

#[test]
fn what_calls_keep_runs_into_the_limit_on_memory_and_is_there_no_more_when_it_is_let_go() {
    with_little_memory(|world| {
        let ended = (0..100).find_map(|_| world.make("keep", Value::Number(5000.0)).err());
        assert_eq!(ended, Some(Error::Limit(Limit::Memory)));
        world.lua.set_global("Kept", Value::Nil).expect("let go");
        assert_eq!(world.make("keep", Value::Number(5000.0)), Ok(vec![Value::Boolean(true)]));
    });
}

#[test]
fn a_program_goes_on_after_it_ran_out_of_memory_and_a_collection_gives_that_back() {
    with_little_memory(|world| {
        world.make("churn", Value::Number(1.0)).expect("it runs");
        world.lua.collect().expect("collected");
        let before = world.lua.memory();
        for _ in 0..3 {
            assert_eq!(world.make("bomb", Value::Nil), Err(Error::Limit(Limit::Memory)));
            assert_eq!(world.make("churn", Value::Number(100.0)), Ok(vec![Value::Boolean(true)]));
        }
        world.lua.collect().expect("collected");
        let after = world.lua.memory();
        assert!(after < before + (256 << 10), "{before} and {after}");
    });
}

/// A call that nests too deep, whose error the program catches: the text it gives for that.
fn overflows(world: &mut World) -> Result<String, Error> {
    let given = world.exec(DEEP, &[Value::Number(1e6)])?;
    assert_eq!(given[0], Value::Boolean(false));
    assert!(world.lua.bytes(given[1]).is_some(), "{given:?}");
    Ok(world.text(given[1]))
}

#[test]
fn a_stack_overflow_after_the_end_of_the_memory_is_caught_as_what_it_is() {
    with_little_memory(|world| {
        for _ in 0..2 {
            assert_eq!(world.make("bomb", Value::Nil), Err(Error::Limit(Limit::Memory)));
            world.lua.collect().expect("collected");
            assert_eq!(overflows(world), Ok("stack overflow".to_owned()));
        }
    });
}

/// Has a function of the host call `error` with a word, and then a chunk that catches a stack overflow of its own.
fn with_an_error_kept(world: &mut World, passes_on: bool) -> Result<Vec<Value>, Error> {
    let deep = world.lua.load(DEEP.0, DEEP.1.as_bytes())?;
    let raise = world.lua.global("error")?;
    let both: HostFunction = Arc::new(move |vm, _| {
        let word = vm.new_string(b"kept for later")?;
        let kept = vm.call(raise, &[word]);
        assert!(kept.is_err());
        let given = vm.call(deep, &[Value::Number(1e6)])?;
        if passes_on { kept?; }
        vm.results(&given)
    });
    let both = world.lua.function("both", both)?;
    world.lua.call(both, &[])
}

#[test]
fn a_stack_overflow_after_an_error_the_host_kept_is_caught_as_what_it_is() {
    with(|world| {
        let given = with_an_error_kept(world, false).expect("it runs");
        assert_eq!(given[0], Value::Boolean(false));
        assert!(world.lua.bytes(given[1]).is_some(), "{given:?}");
        assert_eq!(world.text(given[1]), "stack overflow");
        assert_eq!(overflows(world), Ok("stack overflow".to_owned()));
    });
}

#[test]
fn an_error_the_host_passes_on_is_the_one_it_kept_whatever_it_called_since() {
    with(|world| assert_eq!(message(with_an_error_kept(world, true)), "kept for later"));
}

/// What a host makes counts as what the program makes does, and the program cannot catch that it is too much.
#[test]
fn a_host_that_makes_too_much_for_the_program_ends_the_call() {
    let makers: [(&'static str, HostFunction); 4] = [
        ("array", Arc::new(|vm: &mut Vm, _: Args| {
            let table = vm.new_table()?;
            for i in 1.. {
                vm.raw_set_i(table, i, Value::Boolean(true))?;
            }
            Ok(0)
        })),
        ("fields", Arc::new(|vm: &mut Vm, _: Args| {
            let table = vm.new_table()?;
            for i in 0.. {
                vm.raw_set_field(table, format!("field {i}").as_bytes(), Value::Boolean(true))?;
            }
            Ok(0)
        })),
        ("strings", Arc::new(|vm: &mut Vm, _: Args| {
            for i in 0.. {
                vm.new_string(&vec![b'x'; 100_000 + i])?;
            }
            Ok(0)
        })),
        ("tables", Arc::new(|vm: &mut Vm, _: Args| {
            loop {
                vm.new_table()?;
            }
        })),
    ];
    with_little_memory(|world| {
        for (name, maker) in makers {
            let maker = world.lua.function(name, maker).expect("a function");
            world.lua.pin(maker).expect("pinned");
            assert_eq!(world.make("call", maker), Err(Error::Limit(Limit::Memory)), "{name}");
            assert_eq!(world.make("churn", Value::Number(100.0)), Ok(vec![Value::Boolean(true)]), "{name}");
        }
    });
}

#[test]
fn the_limit_on_the_length_of_strings_holds_for_the_program_and_for_the_host() {
    with(|world| {
        world.lua.set_limits(limits().with_string_length(1000)).expect("limits");
        assert_eq!(world.make("text", Value::Number(1000.0)), Ok(vec![Value::Number(1000.0)]));
        let error = message(world.make("text", Value::Number(1001.0)));
        assert!(error.ends_with("string length overflow"), "{error}");
        assert!(world.lua.string(&[b'x'; 1000]).is_ok());
        let error = message(world.lua.string(&[b'x'; 1001]).map(|text| vec![text]));
        assert_eq!(error, "string length overflow");
    });
}

/// What makes texts asks how long they get, wherever it is.
#[test]
fn no_function_of_the_library_makes_a_text_longer_than_the_limit() {
    with(|world| {
        assert_eq!(world.exec(TEXTS, &[]), Ok(vec![Value::Number(7.0)]));
        world.lua.set_limits(limits().with_string_length(100)).expect("limits");
        for way in 1..=7 {
            let make = |world: &mut World, length: f64| {
                let args = [Value::Number(f64::from(way)), Value::Number(length)];
                let given = world.exec(TEXTS, &args).expect("the chunk runs");
                (given[0], world.text(given[1]))
            };
            let (fine, text) = make(world, 128.0);
            assert_eq!(fine, Value::Boolean(false), "way {way}: {} bytes", text.len());
            assert!(text.ends_with("string length overflow"), "way {way}: {text}");
            let (fine, text) = make(world, 32.0);
            assert_eq!(fine, Value::Boolean(true), "way {way}: {text}");
        }
    });
}

#[cfg(feature = "send")]
#[test]
fn an_interpreter_moves_to_another_thread_with_its_coroutines() {
    with(|world| {
        world.exec(CALLBACKS, &[]).expect("the chunk runs");
        let double = world.subscribed("double");
        world.lua.call(double, &[Value::Number(1.0)]).expect("a number");
        on_its_stack(limits(), || {
            let given = world.lua.call(double, &[Value::Number(21.0)]).expect("a number");
            assert_eq!(given[0], Value::Number(42.0));
        });
    });
}

#[test]
fn interpreters_share_nothing() {
    with(|world| {
        let mut other = World::open(limits(), HASHES[1]);
        for (world, first) in [(&mut *world, 5.0), (&mut other, 8.0)] {
            world.exec(SETTINGS, &[]).expect("the chunk runs");
            let reload = world.lua.global("Reload").expect("a function");
            world.lua.call(reload, &[Value::Number(first)]).expect("a version");
        }
        assert_eq!(world.lua.global("Version"), Ok(Value::Number(6.0)));
        assert_eq!(other.lua.global("Version"), Ok(Value::Number(9.0)));
    });
}

#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn source_that_does_not_parse_is_told_as_the_interpreter_tells_it() {
    with(|world| {
        let error = world.lua.load("new", b"local x = = 1").expect_err("no Lua");
        assert!(error.to_string().ends_with("new:1: unexpected symbol near '='"), "{error}");
    });
}

/// Whoever writes a source can give it the length and the 64-bit FNV-1a hash of one that was compiled.
#[test]
fn a_source_crafted_to_hash_like_a_compiled_one_is_not_taken_for_it() {
    const CRAFTED: &str = "return \"replaced\" -- NfEA5gfOo0C\n";
    let hash = |text: &str| {
        text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        })
    };
    assert_eq!((CRAFTED.len(), hash(CRAFTED)), (ALIKE.1.len(), hash(ALIKE.1)));
    with(|world| {
        let given = world.exec(ALIKE, &[]).expect("the chunk runs");
        assert_eq!(world.text(given[0]), "compiled");
        let crafted = world.exec((ALIKE.0, CRAFTED), &[]);
        if cfg!(any(feature = "interpreter", feature = "open")) {
            assert_eq!(world.text(crafted.expect("the source runs")[0]), "replaced");
        } else {
            assert_eq!(message(crafted), "chunk \"alike\" was not compiled ahead of time");
        }
        let given = world.exec(ALIKE, &[]).expect("the chunk runs again");
        assert_eq!(world.text(given[0]), "compiled");
    });
}

#[cfg(not(any(feature = "interpreter", feature = "open")))]
mod compiled {
    use super::*;

    #[test]
    fn only_source_that_was_compiled_can_be_loaded() {
        with(|world| {
            let other = GREETING.1.replace("hello", "goodbye");
            for (name, text) in [
                ("greeting", other.as_str()),
                ("other", GREETING.1),
                ("new", "local x = = 1"),
            ] {
                let error = world.lua.load(name, text.as_bytes()).expect_err("another chunk");
                assert_eq!(error.to_string(), format!("chunk {name:?} was not compiled ahead of time"));
            }
        });
    }

    #[test]
    fn a_chunk_has_the_globals_it_was_compiled_for() {
        with(|world| {
            let error = message(world.exec(ALONE, &[]));
            assert_eq!(error, "the function at alone:0 was compiled to have globals of its own");
            let chunk = world.lua.load(SETTINGS.0, SETTINGS.1.as_bytes()).expect("the chunk");
            let own = own_globals(&mut world.lua.vm()).expect("globals");
            let error = world.lua.set_env(chunk, own).expect_err("the program's globals");
            assert_eq!(error.to_string(), "the function at settings:0 was compiled to have the program's globals");
        });
    }

    #[test]
    fn the_table_of_globals_is_not_handed_over() {
        with(|world| {
            let globals = Value::Table(world.lua.globals());
            let error = message(world.exec(GREETING, &[globals]));
            assert_eq!(error, "a compiled program cannot be given the table of its globals");
        });
    }

    #[test]
    fn a_function_nobody_handed_over_is_refused() {
        with(|world| {
            let own = world.instance(HOOKS);
            let error = message(world.hook(own, "Unannounced", &[Value::Number(1.0)]));
            assert_eq!(error, "the function at hooks:25 was not compiled for the host to call");
        });
    }
}

/// Sources nobody knew of when the program was compiled.
#[cfg(any(feature = "interpreter", feature = "open"))]
mod loading {
    use super::*;

    #[test]
    fn a_new_source_works_on_the_programs_own_values() {
        with(|world| {
            world.exec(SETTINGS, &[]).expect("the chunk runs");
            world.exec(CALLBACKS, &[]).expect("the chunk runs");
            let text = "local n = ... Mode = 'fast' local was = Reload(n) \
                        function Extra(t) t.seen = Version + Double(n) return t end return was, Call('add', n), Shown";
            let given = world.exec(("new", text), &[Value::Number(4.0)]).expect("the source runs");
            assert_eq!(given[..2], [Value::Number(5.0), Value::Number(4.0)]);
            assert_eq!(world.text(given[2]), "fast 5");
            let given = world.exec(("newer", "return Extra({}).seen, Call('add', 1)"), &[]).expect("the source runs");
            assert_eq!(given, [Value::Number(13.0), Value::Number(5.0)]);
        });
    }

    #[test]
    fn a_source_with_a_fault_is_told_with_its_line() {
        with(|world| {
            let fault = world.lua.load("broken", b"local x = 1\nlocal y = = x");
            let Err(Error::Syntax { chunk, line, message }) = fault else { panic!("{fault:?}") };
            assert_eq!((&*chunk, line, &*message), ("broken", 2, "broken:2: unexpected symbol near '='"));
        });
    }

    #[test]
    fn a_number_is_no_way_to_a_text_longer_than_the_limit() {
        with(|world| {
            world.lua.set_limits(limits().with_string_length(100)).expect("limits");
            let text = "local length, joins = ... local buffer = require('string.buffer').new():put(('x'):rep(length)) \
                        return pcall(function() return joins and buffer .. 123456 or buffer:put(123456):tostring() end)";
            for joins in [false, true] {
                let mut make = |length: f64| {
                    let given = world.exec(("new", text), &[Value::Number(length), Value::Boolean(joins)]);
                    let given = given.expect("the source runs");
                    (given[0], world.text(given[1]))
                };
                let (fine, message) = make(95.0);
                assert_eq!(fine, Value::Boolean(false), "{message}");
                assert!(message.ends_with("string length overflow"), "{message}");
                assert_eq!(make(94.0), (Value::Boolean(true), format!("{}123456", "x".repeat(94))));
            }
        });
    }

    #[test]
    fn a_chunk_has_the_globals_the_program_set_in_place_of_its_own() {
        with(|world| {
            let marked = |world: &mut World| world.exec(MARK, &[]).map(|given| given[0]);
            assert_eq!(marked(world), Ok(Value::Nil));
            let text = "setfenv(0, setmetatable({ Mark = 7 }, { __index = _G }))";
            world.exec(("new", text), &[]).expect("the source runs");
            assert_eq!(marked(world), Ok(Value::Number(7.0)));
        });
    }

    #[test]
    fn an_error_in_a_new_source_says_where_it_was_raised() {
        with(|world| {
            let given = world.exec(("new", "local t = {}\nreturn t.x.y"), &[]);
            assert_eq!(message(given), "new:2: attempt to index field 'x' (a nil value)");
        });
    }

    #[test]
    fn an_error_lists_the_calls_it_came_through() {
        with(|world| {
            let text = "local function inner(t) return (t.x.y) end\nlocal function outer(t) local v = inner(t) return v end\nouter({})";
            for _ in 0..2 {
                let Err(Error::Runtime { traceback, .. }) = world.exec(("new", text), &[]) else { panic!("an error") };
                assert_eq!(traceback, ["new:1", "new:2", "new:3"]);
            }
        });
    }

    #[test]
    fn calls_whose_error_a_function_of_the_host_kept_are_over() {
        with(|world| {
            let attempt: HostFunction = Arc::new(|vm, args| {
                let failed = vm.call(vm.arg(args, 0), &[]).is_err();
                vm.results(&[Value::Boolean(failed)])
            });
            let attempt = world.lua.function("Attempt", attempt).expect("a function");
            world.lua.set_global("Attempt", attempt).expect("a global");
            let text = "local function fails() local t t.x = 1 end\nlocal function tries() return (Attempt(fails)) end\n\
                        assert(tries() and tries())\nlocal text = debug.traceback('now') return text";
            let given = world.exec(("new", text), &[]).expect("the source runs");
            assert_eq!(world.text(given[0]), "now\nstack traceback:\n\tnew:4: in main chunk");
        });
    }

    #[test]
    fn files_come_from_the_hosts_loader() {
        with(|world| {
            let asked = Arc::new(Mutex::new(Vec::new()));
            let names = asked.clone();
            world.lua.set_loader(move |module: &engine::ModuleName| {
                names.lock().expect("the names").push(module.to_string());
                match module.to_string().as_str() {
                    "made/up" => Some(b"local name = ... return { name = name, twice = Double }".to_vec()),
                    "file" => Some(b"return 'a file'".to_vec()),
                    _ => None,
                }
            });
            let text = "local m = require('made' .. '.up') assert(m == require('made.up')) \
                        return m.name, m.twice(4), dofile('fi' .. 'le'), select(2, pcall(require, 'no.where'))";
            let given = world.exec(("new", text), &[]).expect("the source runs");
            assert_eq!(world.text(given[0]), "made.up");
            assert_eq!(given[1], Value::Number(8.0));
            assert_eq!(world.text(given[2]), "a file");
            assert_eq!(
                world.text(given[3]),
                "module 'no.where' not found:\n\tno field package.preload['no.where']\n\tno module 'no/where'"
            );
            assert_eq!(*asked.lock().expect("the names"), ["made/up", "file", "no/where"]);
        });
    }

    #[test]
    fn a_new_source_takes_globals_of_its_own() {
        with(|world| {
            let chunk = world.lua.load("new", b"state = (state or 0) + 1 return state, Double(state)").expect("a chunk");
            world.lua.pin(chunk).expect("pinned");
            for _ in 0..2 {
                let vm = &mut world.lua.vm();
                let (instance, own) = (vm.instantiate_chunk(chunk).expect("an instance"), own_globals(vm).expect("globals"));
                world.lua.set_env(instance, own).expect("set");
                assert_eq!(world.lua.env(instance), Some(own));
                for round in [1.0, 2.0] {
                    let given = world.lua.call(instance, &[]).expect("the source runs");
                    assert_eq!(given, [round, round * 2.0].map(Value::Number));
                }
            }
            assert_eq!(world.lua.global("state"), Ok(Value::Nil));
        });
    }

    #[test]
    fn a_function_that_captured_values_is_no_chunk_to_make_others_of() {
        with(|world| {
            let given = world.exec(("new", "local n = 1 return function() return n end"), &[]).expect("the source runs");
            assert!(world.lua.vm().instantiate_chunk(given[0]).is_err());
        });
    }

    #[test]
    fn functions_of_a_new_source_are_called_back_for_as_long_as_they_are_pinned() {
        for stress in [GcStress::Off, GcStress::Full] {
            with(|world| {
                world.lua.set_gc_stress(stress);
                let text = "local count = 0 Subscribe('add', function(n) count = count + n return count, { count } end) \
                            Subscribe('double', coroutine.wrap(function(n) while true do n = coroutine.yield(n * 2) end end))";
                world.exec(("new", text), &[]).expect("the source runs");
                world.lua.collect().expect("collected");
                for round in 1..=3 {
                    let (add, double) = (world.subscribed("add"), world.subscribed("double"));
                    let given = world.lua.call(add, &[Value::Number(2.0)]).expect("a sum");
                    assert_eq!(given[0], Value::Number(f64::from(round) * 2.0));
                    let given = world.lua.call(double, &[given[0]]).expect("a number");
                    assert_eq!(given[0], Value::Number(f64::from(round) * 4.0));
                }
            });
        }
    }

    #[test]
    fn a_program_goes_by_what_the_host_or_a_new_source_put_in_place_of_its_own() {
        with(|world| {
            world.exec(SETTINGS, &[]).expect("the chunk runs");
            let reload = world.lua.global("Reload").expect("a function");
            let shown = |world: &mut World| {
                let shown = world.lua.global("Shown").expect("a string");
                world.text(shown)
            };
            // As a table of the host's that is none of the numbers it was only ever given.
            let meta = world.lua.vm().new_table().expect("a table");
            let add: HostFunction = Arc::new(|vm, _| vm.results(&[Value::Number(0.5)]));
            let add = world.lua.function("add", add).expect("a function");
            world.lua.vm().raw_set_field(meta, b"__add", add).expect("a field");
            let from = world.lua.vm().new_table().expect("a table");
            world.lua.vm().set_metatable(from, Some(meta)).expect("a metatable");
            assert_eq!(world.lua.call(reload, &[Value::Table(from)]), Ok(vec![Value::Number(0.5)]));
            assert_eq!(shown(world), "slow 0.5");
            world.exec(("new", "function Reload(from) Version = 'v' .. from return Version end"), &[]).expect("it runs");
            let given = world.exec(("newer", "Reload(1) return Version"), &[]).expect("the source runs");
            assert_eq!(world.text(given[0]), "v1");
            assert_eq!(world.lua.call(reload, &[Value::Number(1.0)]), Ok(vec![Value::Number(2.0)]));
            assert_eq!(shown(world), "slow 2");
            let own = own_globals(&mut world.lua.vm()).expect("globals");
            world.lua.set_env(reload, own).expect("set");
            assert_eq!(world.lua.call(reload, &[Value::Number(2.0)]), Ok(vec![Value::Number(3.0)]));
            assert_eq!(world.lua.global("Version"), Ok(Value::Number(2.0)));
            assert_eq!(world.lua.vm().raw_get_field(own, b"Version").expect("a field"), Value::Number(3.0));
        });
    }

    #[test]
    fn a_compiled_function_goes_by_the_globals_and_the_metatable_the_host_gives_another_value() {
        with(|world| {
            world.exec(NAMES, &[]).expect("the chunk runs");
            let given = |world: &mut World, name: &str| {
                let function = world.lua.global(name).expect("a function");
                let given = world.lua.call(function, &[]).expect("a result")[0];
                if given == Value::Nil { "nil".to_owned() } else { world.text(given) }
            };
            assert_eq!((given(world, "Greeting"), given(world, "Color")), ("hello program".into(), "nil".into()));
            let Value::Table(defaults) = world.lua.global("Defaults").expect("a table") else { panic!("a table") };
            let [name, red] = [&b"host"[..], b"red"].map(|text| world.lua.string(text).expect("a string"));
            let vm = &mut world.lua.vm();
            let (own, meta, colors) = (own_globals(vm).expect("globals"), vm.new_table().expect("a table"), vm.new_table().expect("a table"));
            vm.raw_set_field(own, b"Name", name).expect("a field");
            vm.raw_set_field(colors, b"color", red).expect("a field");
            vm.raw_set_field(meta, b"__index", Value::Table(colors)).expect("a field");
            vm.set_metatable(defaults, Some(meta)).expect("a metatable");
            let who = world.lua.global("Who").expect("a function");
            world.lua.set_env(who, own).expect("set");
            assert_eq!((given(world, "Greeting"), given(world, "Color")), ("hello host".into(), "red".into()));
        });
    }

    #[test]
    fn a_compiled_function_that_uses_variables_is_no_chunk_to_make_others_of() {
        with(|world| {
            world.exec(CALLBACKS, &[]).expect("the chunk runs");
            let add = world.subscribed("add");
            assert!(world.lua.vm().instantiate_chunk(add).is_err());
        });
    }

    #[cfg(not(feature = "interpreter"))]
    #[test]
    fn own_globals_set_env_with_plain_table_and_index_g_has_zero_deopts() {
        for stress in [GcStress::Off, GcStress::Full] {
            with(|world| {
                world.lua.set_gc_stress(stress);
                world.lua.explain(true);

                // 1. Plain `env = vm.new_table()` (no metatable) on an `own_globals` chunk that defines closures.
                let plain_envs = [0, 1].map(|_| {
                    let chunk = world.lua.load(SANDBOX.0, SANDBOX.1.as_bytes()).expect("sandbox chunk");
                    let env = world.lua.vm().new_table().expect("plain env");
                    world.lua.pin(Value::Table(env)).expect("pin");
                    world.lua.set_env(chunk, env).expect("set_env");
                    world.lua.call(chunk, &[]).expect("run sandbox");
                    env
                });
                assert_eq!(world.hook(plain_envs[0], "Bump", &[Value::Number(2.0)]), Ok(vec![Value::Number(2.0)]));
                assert_eq!(world.hook(plain_envs[0], "Bump", &[]), Ok(vec![Value::Number(3.0)]));
                assert_eq!(world.hook(plain_envs[1], "Bump", &[Value::Number(10.0)]), Ok(vec![Value::Number(10.0)]));
                assert_eq!(world.lua.explained(), [""; 0], "plain own_globals set_env must not deopt");

                // 2. `env` with `{ __index = _G }` metatable sandbox pattern across instances.
                let bots = [world.instance(HOOKS), world.instance(HOOKS)];
                for tick in 1..=4 {
                    let out = world.hook(bots[0], "OnTick", &[Value::Number(f64::from(tick))]).expect("OnTick");
                    assert_eq!(out, [Value::Nil, Value::Number(0.0), Value::Number(f64::from(tick))]);
                }
                let other = world.hook(bots[1], "OnTick", &[Value::Number(9.0)]).expect("OnTick");
                assert_eq!(other[2], Value::Number(1.0));
                let history = world.hook(bots[0], "History", &[]).expect("History");
                assert_eq!(world.text(history[0]), "1,2,3,4");
                assert_eq!(world.lua.explained(), [""; 0], "own_globals with {{__index=_G}} must not deopt");

                // 3. Shared `{ __index = _G }` metatable across multiple instances of `HOOKS` and `SANDBOX`.
                let shared_meta = {
                    let vm = &mut world.lua.vm();
                    let meta = vm.new_table().expect("shared meta");
                    let globals = Value::Table(vm.globals());
                    vm.raw_set_field(meta, b"__index", globals).expect("__index");
                    vm.pin(Value::Table(meta)).expect("pin");
                    meta
                };
                for script in [HOOKS, SANDBOX] {
                    let chunk = world.lua.load(script.0, script.1.as_bytes()).expect("chunk");
                    let env = {
                        let vm = &mut world.lua.vm();
                        let env = vm.new_table().expect("env");
                        vm.set_metatable(env, Some(shared_meta)).expect("set_metatable");
                        vm.pin(Value::Table(env)).expect("pin");
                        env
                    };
                    world.lua.set_env(chunk, env).expect("set_env");
                    world.lua.call(chunk, &[]).expect("run");
                    let name = if script.0 == HOOKS.0 { "OnTick" } else { "Bump" };
                    world.hook(env, name, &[Value::Number(5.0)]).expect("hook");
                }
                assert_eq!(world.lua.explained(), [""; 0], "shared {{__index=_G}} metatable must not deopt");

                // 4. Plain `ALONE` without metatable also runs with zero deopts.
                let alone_chunk = world.lua.load(ALONE.0, ALONE.1.as_bytes()).expect("alone");
                let alone_env = world.lua.vm().new_table().expect("alone env");
                world.lua.set_env(alone_chunk, alone_env).expect("set_env");
                assert_eq!(world.lua.call(alone_chunk, &[]), Ok(vec![Value::Number(1.0)]));
                assert_eq!(world.lua.call(alone_chunk, &[]), Ok(vec![Value::Number(2.0)]));
                assert_eq!(world.lua.explained(), [""; 0], "plain ALONE must not deopt");
            });
        }
    }

    #[test]
    fn own_globals_soundness_on_host_and_dynamic_mutations() {
        // (a) Host mutates adopted `env` with unexpected field type after `set_env`.
        with(|world| {
            #[cfg(not(feature = "interpreter"))]
            world.lua.explain(true);
            let env = world.instance(HOOKS);
            assert_eq!(world.hook(env, "OnTick", &[Value::Number(1.0)]).expect("tick")[2], Value::Number(1.0));
            #[cfg(not(feature = "interpreter"))]
            assert_eq!(world.lua.explained(), [""; 0]);
            let bad = world.lua.string(b"oops").expect("str");
            world.lua.vm().raw_set_field(env, b"ticks", bad).expect("mutate ticks");
            #[cfg(not(feature = "interpreter"))]
            assert!(!world.lua.explained().is_empty(), "mutating adopted env.ticks to string must deopt");
            assert!(world.hook(env, "OnTick", &[Value::Number(2.0)]).is_err());
        });

        // (b) Host pre-populates `env` with unexpected field type before `set_env`.
        with(|world| {
            #[cfg(not(feature = "interpreter"))]
            world.lua.explain(true);
            let chunk = world.lua.load(SANDBOX.0, SANDBOX.1.as_bytes()).expect("sandbox");
            let env = world.lua.vm().new_table().expect("env");
            let bad = world.lua.string(b"not-a-number").expect("str");
            world.lua.vm().raw_set_field(env, b"count", bad).expect("seed bad count");
            world.lua.set_env(chunk, env).expect("set_env");
            #[cfg(not(feature = "interpreter"))]
            assert!(!world.lua.explained().is_empty(), "pre-populated invalid env must not adopt");
            world.lua.call(chunk, &[]).expect("run");
            assert_eq!(world.hook(env, "Bump", &[Value::Number(5.0)]), Ok(vec![Value::Number(5.0)]));
        });

        // (c) Host mutates adopted `env`'s metatable (`__index` replaced) after `set_env`.
        with(|world| {
            #[cfg(not(feature = "interpreter"))]
            world.lua.explain(true);
            let env = world.instance(HOOKS);
            assert_eq!(world.hook(env, "OnTick", &[Value::Number(7.0)]).expect("tick")[2], Value::Number(1.0));
            #[cfg(not(feature = "interpreter"))]
            assert_eq!(world.lua.explained(), [""; 0]);
            let meta = world.lua.vm().get_metatable(Value::Table(env)).expect("meta");
            let override_tbl = world.lua.vm().new_table().expect("override");
            world.lua.vm().raw_set_field(meta, b"__index", Value::Table(override_tbl)).expect("swap __index");
            #[cfg(not(feature = "interpreter"))]
            assert!(!world.lua.explained().is_empty(), "mutating adopted fallback.__index must deopt");
            // `History()` reads `table.concat` from `_G`, which is now missing in `override_tbl`.
            assert!(world.hook(env, "History", &[]).is_err());
        });

        // (d) Bare `new_table()` (missing `{ __index = _G }`) on `HOOKS` (which reads `_G`) must deopt soundly.
        with(|world| {
            #[cfg(not(feature = "interpreter"))]
            world.lua.explain(true);
            let chunk = world.lua.load(HOOKS.0, HOOKS.1.as_bytes()).expect("hooks");
            let bare = world.lua.vm().new_table().expect("bare");
            world.lua.set_env(chunk, bare).expect("set_env");
            #[cfg(not(feature = "interpreter"))]
            assert!(!world.lua.explained().is_empty(), "bare env on _G-reading chunk must deopt");
            world.lua.call(chunk, &[]).expect("run");
            assert_eq!(world.hook(bare, "OnTick", &[Value::Number(3.0)]).expect("tick")[2], Value::Number(1.0));
            assert!(world.hook(bare, "History", &[]).is_err());
        });

        // (e) Dynamic `loadstring` mutating adopted `env` triggers sound deopt.
        with(|world| {
            #[cfg(not(feature = "interpreter"))]
            world.lua.explain(true);
            let env = world.instance(SANDBOX);
            assert_eq!(world.hook(env, "Bump", &[Value::Number(2.0)]), Ok(vec![Value::Number(2.0)]));
            #[cfg(not(feature = "interpreter"))]
            assert_eq!(world.lua.explained(), [""; 0]);
            let mutator = world.lua.load("mutator", b"local e = ... e.count = 'bad'").expect("load");
            world.lua.call(mutator, &[Value::Table(env)]).expect("mutate via dynamic chunk");
            #[cfg(not(feature = "interpreter"))]
            assert!(!world.lua.explained().is_empty(), "dynamic write to adopted env must deopt");
            assert!(world.hook(env, "Bump", &[Value::Number(1.0)]).is_err());
        });
    }

    #[cfg(not(feature = "interpreter"))]
    #[test]
    fn the_host_is_told_what_was_changed_that_the_program_relied_on() {
        let told = |change: fn(&mut World)| {
            let mut told = Vec::new();
            with(|world| {
                world.lua.explain(true);
                world.exec(("same", "ticks = 3 Shown = 1"), &[]).expect("the source runs");
                assert_eq!(world.lua.explained(), [""; 0], "nothing relies on more than that");
                change(world);
                told = world.lua.explained();
                change(world);
                assert_eq!(world.lua.explained(), [""; 0], "each place is told of once");
            });
            told
        };
        let by_the_host = told(|world| {
            let text = world.lua.string(b"text").expect("a string");
            world.lua.set_global("ticks", text).expect("a global");
        });
        let by_a_source = told(|world| _ = world.exec(("new", "local none\nticks = {}"), &[]).expect("it runs"));
        let line = |change: &str| [format!("global `ticks` was nil or a whole number, set to {change}; 3 functions now run in the evaluator")];
        assert_eq!(by_the_host, line("\"text\" by the host"));
        assert_eq!(by_a_source, line("a table at new:2"));
    }

    #[cfg(not(feature = "interpreter"))]
    #[test]
    fn what_the_host_changes_after_a_call_is_told_without_the_line_the_call_ended_at() {
        with(|world| {
            world.lua.explain(true);
            world.exec(NAMES, &[]).expect("the chunk runs");
            world.exec(("new", "local none\nDefaults = { size = 2 }\nreturn Greeting()"), &[]).expect("it runs");
            assert!(world.lua.explained()[0].contains(" at new:2; "), "what the source changes is its own");
            world.lua.set_global("Name", Value::Number(1.0)).expect("a global");
            let told = world.lua.explained();
            assert!(told[0].starts_with("global `Name` was nil or \"program\", set to 1 by the host; "), "{told:?}");
            assert!(world.exec(("new", "local none\nerror(Name)"), &[]).is_err());
            world.lua.set_global("Who", Value::Number(2.0)).expect("a global");
            let told = world.lua.explained();
            assert!(told[0].contains(", set to 2 by the host; "), "{told:?}");
        });
    }

    /// A function that the program calls once has compiled code for more than that call where the host gets the function.
    #[cfg(not(feature = "interpreter"))]
    #[test]
    fn what_a_chunk_leaves_the_host_is_compiled_for_any_number_of_calls() {
        with(|world| {
            world.lua.explain(true);
            let step = world.exec(STEPS, &[]).expect("the chunk runs")[0];
            world.lua.pin(step).expect("pinned");
            let own = world.instance(WALKS);
            let walk = world.lua.vm().raw_get_field(own, b"Walk").expect("a function");
            world.lua.pin(walk).expect("pinned");
            for function in [step, walk] {
                assert!(runs_as_compiled(world, function, 1.0));
                assert!(runs_as_compiled(world, function, 2.0));
            }
            assert_eq!(world.lua.explained(), [""; 0]);
        });
    }

    #[test]
    fn what_the_host_loads_counts_against_the_limits_on_sources() {
        on_its_stack(limits(), || {
            let mut world = World::open(limits().with_module_count(2).with_module_size(1 << 10), HASHES[0]);
            let long = "-".repeat(1100);
            assert_eq!(world.lua.load("long", long.as_bytes()), Err(Error::Limit(Limit::ModuleSize)));
            for _ in 0..2 {
                world.lua.load("new", b"return 1").expect("a chunk");
            }
            assert_eq!(world.lua.load("new", b"return 1"), Err(Error::Limit(Limit::ModuleCount)));
        });
    }

    #[test]
    fn loading_a_multiline_long_string_stays_within_the_memory_limit() {
        const N: usize = 1 << 20;
        let mut src = Vec::with_capacity(N + 16);
        src.extend_from_slice(b"return [[\n");
        src.resize(src.len() + N, b'\n');
        src.extend_from_slice(b"]]");

        // 1. Direct `Lua::load` of 1 MiB of newlines inside `[[...]]` stays within a 2 MiB memory limit.
        let cap_2m = 2 << 20;
        let lim_2m = limits()
            .with_memory(cap_2m)
            .with_module_size(2 << 20)
            .with_scripts_size(4 << 20)
            .with_string_length(2 << 20);
        on_its_stack(lim_2m, || {
            let mut world = World::open(lim_2m, HASHES[0]);
            let chunk = world.lua.load("newlines", &src).expect("load 1 MiB multiline string");
            assert!(world.lua.memory() <= cap_2m, "memory={}", world.lua.memory());
            let out = world.lua.call(chunk, &[]).expect("run multiline string");
            assert_eq!(world.lua.bytes(out[0]).expect("bytes").len(), N);
        });

        // 2. A tighter 512 KiB memory cap rejects the 1 MiB multiline string with `Limit::Memory`.
        let lim_tight = limits()
            .with_memory(512 << 10)
            .with_module_size(2 << 20)
            .with_scripts_size(4 << 20)
            .with_string_length(2 << 20);
        on_its_stack(lim_tight, || {
            let mut world = World::open(lim_tight, HASHES[0]);
            assert_eq!(
                world.lua.load("newlines_tight", &src),
                Err(Error::Limit(Limit::Memory))
            );
        });

        // 3. `loadstring` on 1 MB of newlines inside `[[...]]` stays within a 4 MiB memory limit.
        let cap_4m = 4 << 20;
        let lim_4m = limits()
            .with_memory(cap_4m)
            .with_module_size(2 << 20)
            .with_scripts_size(4 << 20)
            .with_string_length(2 << 20)
            .with_fuel_per_call(20_000_000)
            .with_fuel_per_tick(20_000_000);
        on_its_stack(lim_4m, || {
            let mut world = World::open(lim_4m, HASHES[0]);
            let ls = b"local s = 'return [[\\n' .. string.rep('\\n', 1000000) .. ']]'\n\
                       local f = assert(loadstring(s))\n\
                       return #f()";
            let res = world.lua.exec("loadstring_newlines", ls).expect("loadstring 1MB newlines");
            assert_eq!(res, vec![Value::Number(1_000_000.0)]);
            assert!(world.lua.memory() <= cap_4m, "memory={}", world.lua.memory());
        });
    }

    #[test]
    fn code_that_is_let_go_gives_its_memory_back() {
        with(|world| {
            let text = format!("return {{ {} }}", "'some text', ".repeat(2_000));
            let load = |world: &mut World| {
                world.lua.load("new", text.as_bytes()).expect("a chunk");
                world.lua.collect().expect("collected");
                world.lua.memory()
            };
            load(world);
            let (before, chunk) = (load(world), world.lua.load("new", text.as_bytes()).expect("a chunk"));
            world.lua.pin(chunk).expect("pinned");
            world.lua.collect().expect("collected");
            assert!(world.lua.memory() > before + text.len() / 2, "{before} and {}", world.lua.memory());
            world.lua.unpin(chunk).expect("let go");
            for _ in 0..50 {
                load(world);
            }
            assert!(world.lua.memory() < before + before / 10, "{before} and {}", world.lua.memory());
        });
    }

    #[test]
    fn a_new_source_moves_to_another_thread_with_its_coroutines() {
        with(|world| {
            let text = "local co = coroutine.wrap(function(n) while true do n = coroutine.yield(Double(n)) end end) co(1) return co";
            let given = world.exec(("new", text), &[]).expect("the source runs");
            world.lua.pin(given[0]).expect("pinned");
            on_its_stack(limits(), || {
                assert_eq!(world.lua.call(given[0], &[Value::Number(21.0)]), Ok(vec![Value::Number(42.0)]));
            });
        });
    }

    #[test]
    fn a_new_source_spends_fuel_as_it_runs_and_none_as_the_host_loads_it() {
        let spent = HASHES.map(|hash| {
            let mut spent = 0;
            on_its_stack(limits(), || {
                let mut world = World::open(limits(), hash);
                let work = world.lua.load("new", WORK.1.replace("item", "thing").as_bytes()).expect("a chunk");
                assert_eq!(world.lua.tick_fuel_left(), limits().fuel_per_tick);
                let given = world.lua.call_with_budget(work, &[Value::Number(500.0)], 1 << 30, Limit::FuelPerCall, false);
                assert_eq!(given.0.expect("the counts")[0], Value::Number(13.0));
                spent = given.1;
                let endless = world.lua.load("endless", b"while true do pcall(function() while true do end end) end").expect("a chunk");
                assert_eq!(world.lua.call(endless, &[]), Err(Error::Limit(Limit::FuelPerCall)));
            });
            spent
        });
        assert_eq!(spent[0], spent[1]);
        assert!((5_000..100_000).contains(&spent[0]), "{spent:?}");
    }

    #[test]
    fn nested_and_yielded_coroutine_host_panic_retires_state() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let retired = Error::Runtime {
            message: "interpreter retired after a host callback panic".to_owned(),
            traceback: Vec::new(),
        };

        // 1. Yielded coroutine panics on its second resume.
        with(|world| {
            let boom = world
                .lua
                .function("boom", Arc::new(|_, _| panic!("yielded coro boom")))
                .expect("boom");
            world.lua.set_global("Boom", boom).expect("set Boom");
            let step = world
                .exec(
                    ("yield_coro", "local co = coroutine.create(function() coroutine.yield(1) Boom() end) return function() return coroutine.resume(co) end"),
                    &[],
                )
                .expect("setup")[0];
            world.lua.pin(step).expect("pin step");
            assert_eq!(
                world.lua.call(step, &[]),
                Ok(vec![Value::Boolean(true), Value::Number(1.0)])
            );
            assert!(catch_unwind(AssertUnwindSafe(|| world.lua.call(step, &[]))).is_err());
            assert_eq!(world.lua.call(step, &[]), Err(retired.clone()));
            assert_eq!(world.lua.collect(), Err(retired.clone()));
            assert_eq!(world.lua.global("math"), Err(retired.clone()));
            assert!(world.lua.vm().new_table().is_err());
        });

        // 2. Nested coroutine (`co1` -> `co2` -> host panic).
        with(|world| {
            let boom = world
                .lua
                .function("boom", Arc::new(|_, _| panic!("nested coro boom")))
                .expect("boom");
            world.lua.set_global("Boom", boom).expect("set Boom");
            let run = world
                .exec(
                    ("nested_coro", "return function() local inner = coroutine.create(function() Boom() end) local outer = coroutine.create(function() coroutine.resume(inner) end) return coroutine.resume(outer) end"),
                    &[],
                )
                .expect("setup")[0];
            world.lua.pin(run).expect("pin run");
            assert!(catch_unwind(AssertUnwindSafe(|| world.lua.call(run, &[]))).is_err());
            assert_eq!(world.lua.call(run, &[]), Err(retired.clone()));
            assert_eq!(world.lua.collect(), Err(retired.clone()));
            assert_eq!(world.lua.load("after", b"return 1"), Err(retired.clone()));
        });

        // 3. Host-reentered nested coroutine (`co1` -> host callback -> `co2` -> panic), both uncaught and caught inside the outer callback.
        for catch_inner in [false, true] {
            with(|world| {
                let boom = world
                    .lua
                    .function("boom", Arc::new(|_, _| panic!("reentered coro boom")))
                    .expect("boom");
                world.lua.set_global("Boom", boom).expect("set Boom");
                let bridge = world
                    .lua
                    .function(
                        "bridge",
                        Arc::new(move |vm, args| {
                            let f = vm.arg(args, 0);
                            if catch_inner {
                                let res = catch_unwind(AssertUnwindSafe(|| vm.call(f, &[])));
                                assert!(res.is_err(), "inner coroutine panic must unwind");
                                assert!(vm.new_table().is_err(), "vm must be retired after inner coroutine panic");
                                Ok(0)
                            } else {
                                let out = vm.call(f, &[])?;
                                vm.results(&out)
                            }
                        }),
                    )
                    .expect("bridge");
                world.lua.set_global("Bridge", bridge).expect("set Bridge");
                let run = world
                    .exec(
                        ("reenter_coro", "return function() local inner = coroutine.wrap(function() Boom() end) local outer = coroutine.create(function() Bridge(inner) end) return coroutine.resume(outer) end"),
                        &[],
                    )
                    .expect("setup")[0];
                world.lua.pin(run).expect("pin run");
                if catch_inner {
                    assert_eq!(world.lua.call(run, &[]), Err(retired.clone()));
                } else {
                    assert!(catch_unwind(AssertUnwindSafe(|| world.lua.call(run, &[]))).is_err());
                }
                assert_eq!(world.lua.call(run, &[]), Err(retired.clone()));
                assert_eq!(world.lua.collect(), Err(retired.clone()));
                assert_eq!(world.lua.global("math"), Err(retired.clone()));
            });
        }
    }
}

#[cfg(feature = "counts")]
mod with_fuel {
    use super::*;

    #[test]
    fn a_call_ends_with_its_fuel_and_nothing_catches_that() {
        on_its_stack(limits(), || {
            let mut world = World::open(limits().with_fuel_per_call(100_000).with_fuel_per_tick(150_000), HASHES[0]);
            let printed = Arc::new(Mutex::new(Vec::new()));
            let sink = printed.clone();
            world.lua.set_print(Box::new(move |text| sink.lock().expect("the sink").extend_from_slice(text)));
            assert_eq!(world.exec(ENDLESS, &[]), Err(Error::Limit(Limit::FuelPerCall)));
            assert_eq!(world.lua.tick_fuel_left(), 50_000);
            assert_eq!(world.exec(ENDLESS, &[]), Err(Error::Limit(Limit::FuelPerTick)));
            assert_eq!(world.lua.tick_fuel_left(), 0);
            world.lua.begin_tick();
            assert_eq!(world.exec(MODULES, &[]).expect("the chunk runs")[0], Value::Number(12.0));
            assert_eq!(*printed.lock().expect("the sink"), b"");
        });
    }

    #[test]
    fn a_stack_overflow_after_the_end_of_the_fuel_is_caught_as_what_it_is() {
        on_its_stack(limits(), || {
            let mut world = World::open(limits().with_fuel_per_call(100_000).with_fuel_per_tick(350_000), HASHES[0]);
            assert_eq!(world.exec(ENDLESS, &[]), Err(Error::Limit(Limit::FuelPerCall)));
            assert_eq!(overflows(&mut world), Ok("stack overflow".to_owned()));
            world.lua.set_limits(limits().with_fuel_per_call(100_000).with_fuel_per_tick(50_000)).expect("limits");
            assert_eq!(world.exec(ENDLESS, &[]), Err(Error::Limit(Limit::FuelPerTick)));
            world.lua.begin_tick();
            assert_eq!(overflows(&mut world), Ok("stack overflow".to_owned()));
        });
    }

    #[test]
    fn new_limits_give_the_tick_its_fuel() {
        with(|world| {
            world.lua.set_limits(limits().with_fuel_per_call(0)).expect("limits");
            assert_eq!(world.exec(MODULES, &[]), Err(Error::Limit(Limit::FuelPerCall)));
            world.lua.set_limits(limits().with_fuel_per_tick(70_000)).expect("limits");
            assert_eq!(world.lua.tick_fuel_left(), 70_000);
            assert_eq!(world.exec(ENDLESS, &[]), Err(Error::Limit(Limit::FuelPerTick)));
            world.lua.set_limits(limits()).expect("limits");
            assert_eq!(world.exec(MODULES, &[]).expect("the chunk runs")[0], Value::Number(12.0));
        });
    }

    #[test]
    fn what_a_call_spends_depends_on_no_key() {
        let spent = HASHES.map(|hash| {
            let mut spent = 0;
            on_its_stack(limits(), || {
                let mut world = World::open(limits(), hash);
                let chunk = world.lua.load(WORK.0, WORK.1.as_bytes()).expect("the chunk");
                let (given, fuel) = world.lua.call_with_budget(chunk, &[Value::Number(500.0)], 1 << 30, Limit::FuelPerCall, false);
                assert_eq!(given.expect("the counts"), [13.0, 3114.0, 500.0].map(Value::Number));
                spent = fuel;
            });
            spent
        });
        assert_eq!(spent[0], spent[1]);
        assert!((5_000..100_000).contains(&spent[0]), "{spent:?}");
    }

    #[test]
    fn the_host_charges_for_its_own_work() {
        with(|world| {
            let charge = world.lua.global("Charge").expect("a function");
            let (given, spent) = world.lua.call_with_budget(charge, &[Value::Number(5_000.0)], 10_000, Limit::FuelPerCall, false);
            assert_eq!(given, Ok(Vec::new()));
            assert!((5_000..5_100).contains(&spent), "{spent}");
            let (given, spent) = world.lua.call_with_budget(charge, &[Value::Number(50_000.0)], 10_000, Limit::FuelPerCall, false);
            assert_eq!((given, spent), (Err(Error::Limit(Limit::FuelPerCall)), 10_000));
        });
    }

    #[test]
    fn lua_vm_arms_per_call_fuel_and_matches_interpreter() {
        with(|world| {
            let globals = world.lua.globals();
            world.lua.set_limits(limits().with_fuel_per_call(0).with_fuel_per_tick(50_000)).expect("limits");
            assert!(matches!(
                world.lua.vm().raw_get_field(globals, b"math"),
                Err(LuaError::Limit(Limit::FuelPerCall))
            ));
            assert!(matches!(
                world.lua.vm().new_table(),
                Err(LuaError::Limit(Limit::FuelPerCall))
            ));
            // Top-level Lua::vm() borrows never spend tick fuel, and Lua::global stays unmetered at top level.
            assert_eq!(world.lua.tick_fuel_left(), 50_000);
            assert!(matches!(world.lua.global("math"), Ok(Value::Table(_))));

            // Tight per-call budget applies across calls on one borrow and refreshes on the next.
            world.lua.set_limits(limits().with_fuel_per_call(25).with_fuel_per_tick(50_000)).expect("limits");
            {
                let vm = &mut world.lua.vm();
                assert_eq!(vm.fuel_left(), 25);
                assert!(matches!(vm.raw_get_field(globals, b"math"), Ok(Value::Table(_))));
                assert!(vm.fuel_left() < 25);
                assert!(matches!(vm.charge_fuel(25), Err(LuaError::Limit(Limit::FuelPerCall))));
            }
            assert_eq!(world.lua.tick_fuel_left(), 50_000);
            assert_eq!(world.lua.vm().fuel_left(), 25);

            // Restoring normal limits preserves exact call and callback fuel accounting.
            world.lua.set_limits(limits().with_fuel_per_call(10_000).with_fuel_per_tick(50_000)).expect("limits");
            let charge = world.lua.global("Charge").expect("Charge");
            let (given, spent) = world.lua.call_with_budget(charge, &[Value::Number(1_234.0)], 5_000, Limit::FuelPerCall, true);
            assert_eq!(given, Ok(Vec::new()));
            assert!((1_234..1_350).contains(&spent), "{spent}");
            assert_eq!(world.lua.tick_fuel_left(), 50_000 - spent);
        });
    }
}

#[cfg(not(feature = "counts"))]
#[test]
fn a_program_that_does_not_count_fuel_spends_none_and_never_runs_out() {
    with(|world| {
        let chunk = world.lua.load(WORK.0, WORK.1.as_bytes()).expect("the chunk");
        let (given, spent) = world.lua.call_with_budget(chunk, &[Value::Number(500.0)], 10, Limit::FuelPerCall, true);
        assert_eq!((given.expect("the counts")[0], spent), (Value::Number(13.0), 0));
        assert_eq!(world.lua.tick_fuel_left(), limits().fuel_per_tick);
    });
}

#[test]
fn crafted_nan_payloads_cannot_forge_tagged_values_at_host_boundary() {
    let patterns: &[u64] = &[
        0x7ff0_0000_0000_0001, // positive sNaN
        0x7ff8_0000_0000_0000, // canonical positive qNaN
        0x7ff8_0000_0000_0001, // positive qNaN with payload
        0xfff0_0000_0000_0001, // negative sNaN
        0xfff8_0000_0000_0000, // canonical negative qNaN
        0xfff8_ffff_ffff_ffff, // highest NaN below tagged range
        0xfff9_0000_0000_0000, // tagged nil bit pattern
        0xfff9_0000_0000_0001, // tagged false bit pattern
        0xfff9_0000_0000_0002, // tagged true bit pattern
        0xfffa_0000_0000_0000, // tagged empty short string
        0xfffa_0001_0000_0041, // tagged short string "A"
        0xfffb_0000_0000_0000, // tagged heap string index 0
        0xfffb_0001_0000_0001, // tagged long string
        0xfffc_0000_0000_0000, // tagged table index 0 (globals)
        0xfffc_0000_0000_0001, // tagged table index 1
        0xfffc_0000_7fff_ffff, // tagged out-of-bounds table index
        0xfffd_0000_0000_0001, // tagged function index 1
        0xfffd_0000_7fff_ffff, // tagged out-of-bounds function index
        0xfffe_0000_0000_0000, // tagged userdata index 0
        0xfffe_0000_7fff_ffff, // tagged out-of-bounds userdata index
        0xffff_0000_0000_0000, // tagged thread index 0
        0xffff_8000_0000_0000, // tagged cell index 0
        0xffff_ffff_ffff_ffff, // all-ones NaN
    ];

    with(|world| {
        for &bits in patterns {
            let crafted = f64::from_bits(bits);
            assert!(crafted.is_nan(), "pattern {bits:#018x} must be NaN");
            let value = Value::Number(crafted);

            world.lua.set_global("Mode", value).expect("set_global accepts NaN");
            let tbl = {
                let vm = &mut world.lua.vm();
                let tbl = vm.new_table().expect("table");
                vm.raw_set_field(tbl, b"v", value).expect("raw_set_field accepts NaN");
                vm.raw_set_i(tbl, 1, value).expect("raw_set_i accepts NaN");
                // Crafted NaN keys must be rejected as NaN, never treated as nil/bool/table/string.
                assert!(
                    vm.raw_set(tbl, value, Value::Number(1.0)).is_err(),
                    "raw_set must reject NaN key {bits:#018x}"
                );
                assert_eq!(
                    vm.raw_get(tbl, value).expect("raw_get with NaN key"),
                    Value::Nil,
                    "raw_get with NaN key {bits:#018x} must return nil"
                );
                assert!(
                    vm.raw_next(tbl, value).is_err(),
                    "raw_next must reject NaN key {bits:#018x}"
                );
                assert_eq!(
                    vm.get_metatable(value),
                    None,
                    "get_metatable on NaN {bits:#018x} must return None"
                );
                tbl
            };

            *world.nan_bits.lock().expect("nan bits") = bits;

            let out = world
                .exec(NAN, &[value, Value::Table(tbl)])
                .unwrap_or_else(|e| panic!("pattern {bits:#018x} failed: {e:?}"));
            assert_eq!(out.len(), 20, "pattern {bits:#018x}");
            for channel in 0..5 {
                let base = channel * 3;
                assert_eq!(
                    world.text(out[base]),
                    "number",
                    "channel {channel} type mismatch for {bits:#018x}"
                );
                assert_eq!(
                    out[base + 1],
                    Value::Boolean(true),
                    "channel {channel} (x ~= x) mismatch for {bits:#018x}"
                );
                assert_eq!(
                    world.text(out[base + 2]),
                    "nan",
                    "channel {channel} tostring mismatch for {bits:#018x}"
                );
                match out[15 + channel] {
                    Value::Number(n) => assert!(n.is_nan(), "channel {channel} return not NaN for {bits:#018x}"),
                    other => panic!("channel {channel} returned {other:?} for {bits:#018x}"),
                }
            }

            // Calling a crafted NaN must fail as attempting to call a number, never dispatch a function.
            let called = world.lua.call(value, &[]);
            assert!(
                called.is_err(),
                "calling NaN {bits:#018x} must fail, got {called:?}"
            );

            // Pinning, collecting, and unpinning must never treat NaN payload as a collectable handle.
            world.lua.pin(value).expect("pin NaN");
            world.lua.collect().expect("collect with pinned NaN");
            assert_eq!(world.lua.unpin(value), Ok(true), "unpin NaN {bits:#018x}");
        }
    });
}

#[test]
fn observe_missing_reads_reports_missing_keys_with_exact_parity() {
    with(|world| {
        let globals = world.lua.globals();
        assert!(
            world
                .lua
                .vm()
                .observe_missing_reads(&[globals; MAX_OBSERVED_TABLES + 1], Some(Arc::new(|_, _| {})))
                .is_err()
        );
        let window = world.lua.vm().new_table().expect("window");
        let options = world.lua.vm().new_table().expect("options");
        world
            .lua
            .vm()
            .raw_set_field(options, b"window", Value::Table(window))
            .expect("set window");
        world.lua.pin(Value::Table(options)).expect("pin options");

        let seen = Arc::new(Mutex::new(Vec::<(TableId, Vec<u8>)>::new()));
        let capture = Arc::clone(&seen);
        world
            .lua
            .vm()
            .observe_missing_reads(
                &[globals, window],
                Some(Arc::new(move |table, key| {
                    capture.lock().expect("seen").push((table, key.to_vec()));
                })),
            )
            .expect("install observer");

        // Host raw reads never report.
        assert_eq!(world.lua.global("UnobservedHostRead"), Ok(Value::Nil));
        assert!(seen.lock().expect("seen").is_empty());

        // Compiled global read of unset `Mode` in SETTINGS reports `(globals, b"Mode")`.
        world.exec(SETTINGS, &[]).expect("run settings");
        let reload = world.lua.global("Reload").expect("Reload");
        let out = world.lua.call(reload, &[Value::Number(1.0)]).expect("Reload");
        assert_eq!(out, vec![Value::Number(2.0)]);

        // Compiled field read of unset `options.window.width` in HOOKS reports `(window, b"width")`.
        let hook_env = world.instance(HOOKS);
        let out = world
            .hook(hook_env, "OnMissing", &[Value::Table(options)])
            .expect("OnMissing");
        assert_eq!(out, vec![Value::Nil]);

        assert_eq!(
            *seen.lock().expect("seen"),
            vec![(globals, b"Mode".to_vec()), (window, b"width".to_vec())]
        );

        // Once present, neither field reports.
        seen.lock().expect("seen").clear();
        world
            .lua
            .vm()
            .raw_set_field(window, b"width", Value::Number(640.0))
            .expect("set width");
        let out = world
            .hook(hook_env, "OnMissing", &[Value::Table(options)])
            .expect("OnMissing present");
        assert_eq!(out, vec![Value::Number(640.0)]);
        assert!(seen.lock().expect("seen").is_empty());

        // Removing the observer stops further notifications.
        world
            .lua
            .vm()
            .observe_missing_reads(&[], None)
            .expect("clear observer");
        let _ = world.lua.call(reload, &[Value::Number(2.0)]).expect("Reload after clear");
        assert!(seen.lock().expect("seen").is_empty());
    });
}

#[test]
fn top_level_vm_call_is_refused_with_exact_parity() {
    with(|world| {
        let double = world.lua.global("Double").expect("Double");
        world.lua.begin_tick();
        let before = world.lua.tick_fuel_left();
        assert!(world.lua.vm().call(double, &[Value::Number(3.0)]).is_err());
        assert_eq!(world.lua.tick_fuel_left(), before);
        let (res, _) = world
            .lua
            .with_budget(10_000, Limit::FuelPerCall, |vm| {
                vm.call(double, &[Value::Number(3.0)])
            });
        assert_eq!(
            message(res),
            "Vm::call requires an active host callback; use Lua::call at top level"
        );
        assert_eq!(
            world.lua.call(double, &[Value::Number(3.0)]),
            Ok(vec![Value::Number(6.0)])
        );
    });
}

#[cfg(not(feature = "interpreter"))]
#[test]
fn caught_host_callback_panic_restores_hosting_and_vm_fuel() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    with(|world| {
        world
            .lua
            .set_limits(limits().with_fuel_per_call(1_000).with_fuel_per_tick(50_000))
            .expect("limits");
        let ok_fn = world
            .lua
            .function("ok_fn", Arc::new(|vm, _| vm.results(&[Value::Number(42.0)])))
            .expect("ok_fn");
        let boom = world
            .lua
            .function(
                "boom",
                Arc::new(|vm, _| {
                    vm.charge_fuel(950)?;
                    panic!("host callback boom");
                }),
            )
            .expect("boom");
        let nested_boom = world
            .lua
            .function(
                "nested_boom",
                Arc::new(move |vm, _| {
                    let out = vm.call(boom, &[])?;
                    vm.results(&out)
                }),
            )
            .expect("nested_boom");
        world.lua.pin(ok_fn).expect("pin ok_fn");
        world.lua.pin(boom).expect("pin boom");
        world.lua.pin(nested_boom).expect("pin nested_boom");

        let assert_recovered = |lua: &mut Lua| {
            #[cfg(feature = "counts")]
            assert_eq!(lua.vm().fuel_left(), 1_000);
            assert!(lua.global("math").is_ok());
            assert_eq!(lua.vm().call(ok_fn, &[]), Err(LuaError::Runtime));
            assert_eq!(lua.call(ok_fn, &[]), Ok(vec![Value::Number(42.0)]));
        };

        // 1. Direct host callback panic caught with `catch_unwind`.
        assert!(catch_unwind(AssertUnwindSafe(|| world.lua.call(boom, &[]))).is_err());
        assert_recovered(&mut world.lua);

        // 2. Nested callback (`nested_boom` -> `vm.call(boom)`) panic caught with `catch_unwind`.
        assert!(catch_unwind(AssertUnwindSafe(|| world.lua.call(nested_boom, &[]))).is_err());
        assert_recovered(&mut world.lua);

        // 3. Panic inside `with_budget` restores fuel and hosting cleanly.
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                world
                    .lua
                    .with_budget(200, Limit::FuelPerCall, |vm| -> Result<(), LuaError> {
                        vm.charge_fuel(150)?;
                        panic!("with_budget boom");
                    })
            }))
            .is_err()
        );
        assert_recovered(&mut world.lua);

        // 4. Repeated caught panics (> MAX_C_DEPTH = 200) must not leak c_depth, hosting, or stack floor.
        for _ in 0..205 {
            assert!(catch_unwind(AssertUnwindSafe(|| world.lua.call(nested_boom, &[]))).is_err());
        }
        assert_recovered(&mut world.lua);
    });
}

/// How much each object of the host holds in the tests of finalizers, and how much the program may.
const HELD: usize = 64 << 10;
const ROOM: usize = 8 << 20;
/// More objects than there is room for, by far.
const MANY: usize = 4096;
/// The ways to drop them that every engine collects in.
const DROPPED: [&str; 10] = [
    "called",
    "protected",
    "added",
    "indexed",
    "helped",
    "led",
    "rested",
    "halved",
    "recovered",
    "resumed",
];

/// Runs a test in which `Make` gives an object of the host that holds much, as do `object + object` and `object.part`. All
/// of them have a finalizer: it is given how many ran before it, and the first table that `Make` was given. `Make(true)`
/// tells whether any ran.
fn with_objects(
    finalizer: impl Fn(&mut Vm, usize, Option<TableId>) -> Result<(), LuaError> + Send + Sync + 'static,
    test: impl FnOnce(&mut World, &dyn Fn() -> usize) + Send,
) {
    let limits = limits().with_memory(ROOM).with_fuel_per_call(1 << 30).with_fuel_per_tick(1 << 32);
    on_its_stack(limits, move || {
        let world = &mut World::open(limits, HASHES[0]);
        let (finalized, given) = (Arc::new(Mutex::new(0)), Arc::new(Mutex::new(None)));
        let (count, table) = (finalized.clone(), given.clone());
        let finalizer: HostFunction = Arc::new(move |vm, _| {
            let before = {
                let mut count = count.lock().expect("the count");
                *count += 1;
                *count - 1
            };
            let table = *table.lock().expect("the table");
            finalizer(vm, before, table)?;
            Ok(0)
        });
        let finalizer = world.lua.function("finalizer", finalizer).expect("a function");
        let vm = &mut world.lua.vm();
        let meta = vm.new_table().expect("a table");
        vm.pin(Value::Table(meta)).expect("pinned");
        let ran = finalized.clone();
        let make: HostFunction = Arc::new(move |vm, args| {
            match vm.arg(args, 0) {
                Value::Table(table) => _ = given.lock().expect("the table").get_or_insert(table),
                Value::Boolean(true) => {
                    let any = *ran.lock().expect("the count") > 0;
                    return vm.results(&[Value::Boolean(any)]);
                }
                _ => {}
            }
            let object = vm.userdata((), Some(meta), HELD)?;
            vm.results(&[object])
        });
        let make = world.lua.function("Make", make).expect("a function");
        world.lua.set_global("Make", make).expect("a global");
        let vm = &mut world.lua.vm();
        for (event, function) in [("__gc", finalizer), ("__add", make), ("__index", make)] {
            vm.raw_set_field(meta, event.as_bytes(), function).expect("set");
        }
        test(world, &|| *finalized.lock().expect("the count"));
    });
}

/// One call of the program that has the host make many objects and keeps none does not run out of memory: they are
/// finalized as it goes, however it has them made. (One call of the library that calls back is no place where a closed
/// program collects.)
#[test]
fn objects_that_one_long_call_drops_are_finalized_while_it_runs() {
    let mut ways = DROPPED.to_vec();
    if cfg!(any(feature = "open", feature = "interpreter")) {
        ways.push("replaced");
    }
    for how in ways {
        with_objects(|_, _, _| Ok(()), |world, finalized| {
            let name = world.lua.string(how.as_bytes()).expect("a string");
            let count = Value::Number(MANY as f64);
            assert_eq!(world.exec(DROPPING, &[name, count]), Ok(vec![count]), "{how}");
            assert!(finalized() > MANY - ROOM / HELD, "{how}: {} were finalized", finalized());
        });
    }
}

/// Every finalizer costs the same wherever it runs. When that is each engine finds for itself, so all have run at the end.
#[cfg(feature = "counts")]
#[test]
fn finalizers_that_run_during_a_call_cost_what_they_do_after_it() {
    with_objects(|vm, _, _| vm.charge_fuel(10), |world, finalized| {
        world.lua.begin_tick();
        let before = world.lua.tick_fuel_left();
        let count = Value::Number(MANY as f64);
        assert_eq!(world.exec(FLEETING, &[count]), Ok(vec![count]));
        world.lua.collect().expect("collected");
        assert_eq!(finalized(), MANY);
        assert_eq!(before - world.lua.tick_fuel_left(), 81_924, "units");
    });
}

/// A finalizer of the host stores something else where compiled code under way goes by what was there: what comes after
/// goes by the new value, in the function that made the object and in those it calls. So does one that only asks the host
/// for what the compiler knows.
#[test]
fn a_loop_notices_what_a_finalizer_of_the_host_changes_while_it_runs() {
    let change = |vm: &mut Vm, before: usize, table: Option<TableId>| {
        let (0, Some(table)) = (before, table) else { return Ok(()) };
        let [text, more] = [b"21", b"on"].map(|text| vm.new_string(text));
        vm.raw_set_field(table, b"value", text?)?;
        vm.raw_set_field(table, b"more", more?)
    };
    for (place, line) in [("made", 12), ("asked", 21)] {
        with_objects(change, |world, _| {
            #[cfg(feature = "open")]
            world.lua.explain(true);
            let name = world.lua.string(place.as_bytes()).expect("a string");
            let given = world.exec(CHANGING, &[name, Value::Number(MANY as f64)]).expect("it runs");
            assert_eq!(given[..3], [4.0, 42.0, 42.0].map(Value::Number), "{place}");
            let texts: Vec<String> = given[3..].iter().take(3).map(|text| world.text(*text)).collect();
            let asked = place == "asked";
            assert_eq!(texts.join(" "), ["slow on", "slow on scripts"][usize::from(asked)]);
            // The interpreter collects between any two instructions.
            if asked && !cfg!(feature = "interpreter") {
                assert_eq!(given[6], Value::Boolean(false), "it is noticed late");
            }
            #[cfg(feature = "open")]
            {
                let told = world.lua.explained();
                let expected = format!("field `value` was 2, set to \"21\" at changing:{line}; ");
                assert!(told[0].starts_with(&expected), "{told:?}");
            }
            let _ = line;
        });
    }
}

/// The same objects with a collection at every chance: each is finalized once, and nothing else goes with them.
#[test]
fn each_object_is_finalized_once_when_everything_dead_goes_at_once() {
    const FEW: usize = 100;
    for how in DROPPED {
        with_objects(|_, _, _| Ok(()), |world, finalized| {
            world.lua.set_gc_stress(GcStress::Full);
            let name = world.lua.string(how.as_bytes()).expect("a string");
            world.lua.pin(name).expect("pinned");
            let count = Value::Number(FEW as f64);
            assert_eq!(world.exec(DROPPING, &[name, count]), Ok(vec![count]), "{how}");
            // The last of them wait for the next call.
            assert!(finalized() + 2 >= FEW, "{how}: {} were finalized", finalized());
            world.lua.collect().expect("collected");
            // One more was there for `added` and `indexed`.
            assert_eq!(finalized(), FEW + 1, "{how}");
        });
    }
}

/// Finalizers that wait may be loaded code, which collects while it runs: what the host is about to be given stays.
#[cfg(any(feature = "open", feature = "interpreter"))]
#[test]
fn a_finalizer_that_collects_takes_nothing_the_host_is_given() {
    let model = "ran = 0
        local model = newproxy(true)
        getmetatable(model).__gc = function()
          local held = {}
          for i = 1, 20 do held[i] = ('other text ' .. i):rep(3) end
          ran = ran + 1
        end
        return model";
    // The interpreter has every collection of the kind paid for.
    let limits = limits().with_fuel_per_call(1 << 40).with_fuel_per_tick(1 << 40);
    for stress in [GcStress::Off, GcStress::Full] {
        on_its_stack(limits, || {
            let world = &mut World::open(limits, HASHES[0]);
            let model = world.exec(("model", model), &[]).expect("it runs")[0];
            world.lua.pin(model).expect("pinned");
            world.lua.set_gc_stress(stress);
            let count = Value::Number(200.0);
            assert_eq!(world.exec(WAITING, &[model, count]), Ok(vec![count]), "{stress:?}");
            world.lua.set_gc_stress(GcStress::Off);
            world.lua.collect().expect("collected");
            assert_eq!(world.lua.global("ran"), Ok(count), "{stress:?}");
        });
    }
}

/// A program that was compiled for no host has one all the same. What it does by itself does not tell that there are
/// finalizers: the collector comes by the first of them where compiled code leaves things to it, and lets it be. Then that
/// code must hear of it, and all of them run while the call does.
#[cfg(feature = "open")]
#[test]
fn a_program_that_knows_of_no_host_has_its_objects_finalized_while_a_call_runs() {
    let limits = limits().with_memory(ROOM).with_fuel_per_call(1 << 30).with_fuel_per_tick(1 << 32);
    on_its_stack(limits, || {
        let world = &mut World::over("plain", limits, HASHES[0]);
        let (count, kind) = (Arc::new(Mutex::new(0)), Mutex::new(None));
        let finalized = count.clone();
        let finalizer: HostFunction = Arc::new(move |_, _| {
            *finalized.lock().expect("the count") += 1;
            Ok(0)
        });
        let make: HostFunction = Arc::new(move |vm, args| {
            let mut kind = kind.lock().expect("the kind");
            if let Value::Table(table) = vm.arg(args, 0) {
                *kind = Some(table);
            }
            vm.userdata((), *kind, HELD).map(|_| 0)
        });
        let finalizer = world.lua.function("finalizer", finalizer).expect("a function");
        let make = world.lua.function("Make", make).expect("a function");
        world.lua.set_global("Finalizer", finalizer).expect("a global");
        world.lua.set_global("Make", make).expect("a global");
        let (event, many) = (world.lua.string(b"__gc").expect("a string"), Value::Number(MANY as f64));
        let text = "return require('steady')(...)";
        assert_eq!(world.exec(("new", text), &[many, event]), Ok(vec![many]));
        let count = *count.lock().expect("the count");
        assert!(count > MANY - ROOM / HELD, "{count} were finalized");
    });
}

/// Runs `lone/main.lua` under each of some limits on how deep calls nest, and then loaded code that runs the same file twice.
/// What that gave is given back, and what was told of the first of those runs.
#[cfg(any(feature = "open", feature = "interpreter"))]
fn runs_of_a_file(depth: u32) -> (Vec<Value>, Vec<String>) {
    let limits = Limits::DEFAULT.with_call_depth(depth);
    let mut runs = (Vec::new(), Vec::new());
    on_its_stack(limits, || {
        let world = &mut World::over("lone", limits, HASHES[0]);
        #[cfg(feature = "open")]
        let first = world.lua.run(&[]);
        #[cfg(feature = "interpreter")]
        let first = world.exec(("main.lua", include_str!("lone/main.lua")), &[]);
        let first = first.expect("it runs");
        #[cfg(feature = "open")]
        world.lua.explain(true);
        let again = "local made = dofile('counter') return made.add(10), made.add(20)";
        let second = world.exec(("again", again), &[]).expect("it runs");
        #[cfg(feature = "open")]
        runs.1.extend(world.lua.explained());
        let third = world.exec(("again", again), &[]).expect("it runs");
        runs.0 = [first, second, third].concat();
    });
    runs
}

/// The one run that a program was compiled for is over also when there was no room for it: any other has variables of its own.
#[cfg(any(feature = "open", feature = "interpreter"))]
#[test]
fn a_file_whose_only_run_found_no_room_is_run_anew_by_others() {
    let numbers = |numbers: &[f64]| numbers.iter().map(|n| Value::Number(*n)).collect::<Vec<_>>();
    let again = numbers(&[10.0, 30.0, 10.0, 30.0]);
    let mut had_room = Vec::new();
    for depth in 3..=8 {
        let (given, told) = runs_of_a_file(depth);
        let has_room = given[0] == Value::Boolean(true);
        let first = if has_room { numbers(&[1.0, 3.0]) } else { vec![Value::Boolean(false); 2] };
        assert_eq!(given[1..], [first, again.clone()].concat(), "{depth} calls deep");
        let is_told = told.len() == 1 && told[0].contains("counter");
        assert_eq!(is_told, cfg!(feature = "open"), "{depth} calls deep: {told:?}");
        had_room.push(has_room);
    }
    assert!(had_room.contains(&false) && had_room.contains(&true), "{had_room:?}");
}

/// Loaded code protects calls of the library's functions for coroutines, deeper and deeper until the stack ends, and has a
/// function of the library make a table of each error. It gives how many of those there were and how many kept what was
/// put into them.
#[cfg(feature = "open")]
const PROTECTED: Script = (
    "protected",
    "local make = package.preload['string.buffer']
    local made, kept = 0, 0
    local function down()
        for _, resume in ipairs { coroutine.resume, coroutine.wrap(function() error() end) } do
            local ok, given = xpcall(resume, make)
            if type(given) == 'table' then
                made = made + 1
                given.first, given[1] = made, made
                kept = kept + ((given.first == made and given[1] == made) and 1 or 0)
            end
        end
        return pcall(down)
    end
    coroutine.wrap(down)()
    down()
    return made, kept",
);

/// Wherever the stack ends: also right between a call that finds no room and the handler, which finds some.
#[cfg(feature = "open")]
#[test]
fn a_table_that_a_handler_makes_of_a_call_that_found_no_room_is_like_any_other() {
    on_its_stack(limits(), || {
        for more in (0..16 << 10).step_by(128) {
            let world = &mut World::over("plain", limits(), HASHES[0]);
            world.lua.set_stack_bytes((256 << 10) + more);
            let given = world.exec(PROTECTED, &[]).expect("it runs");
            assert_eq!(given[0], given[1], "{more} more bytes of stack");
            assert!(matches!(given[0], Value::Number(made) if made > 10.0), "{given:?}");
        }
    });
}

/// A model for `newproxy` whose finalizer is loaded code. It counts in the global `ran`.
#[cfg(any(feature = "open", feature = "interpreter"))]
fn model(world: &mut World) -> Value {
    let text = "ran = 0
        local model = newproxy(true)
        getmetatable(model).__gc = function() ran = ran + 1 end
        return model";
    let model = world.exec(("model", text), &[]).expect("it runs")[0];
    world.lua.pin(model).expect("pinned");
    model
}

/// Where calls are nested too deep for another one, `xpcall` still calls a function of the host. A finalizer that waits
/// there has no room to run: it waits on, whichever level left it.
#[cfg(any(feature = "open", feature = "interpreter"))]
#[test]
fn a_handler_of_the_host_is_called_where_a_finalizer_has_no_room() {
    let limits = limits().with_fuel_per_call(1 << 40).with_fuel_per_tick(1 << 40);
    on_its_stack(limits, || {
        let world = &mut World::open(limits, HASHES[0]);
        let (model, handler) = (model(world), world.lua.global("Shout").expect("a function"));
        let levels = 180..=200;
        let count = levels.clone().count();
        for level in levels {
            world.lua.set_gc_stress(GcStress::Full);
            let given = world.exec(DEEPEST, &[model, handler, Value::Number(level.into())]).expect("it runs");
            assert_eq!(given[0], Value::Boolean(false));
            let said = world.text(given[1]);
            assert!(said.contains("STACK OVERFLOW"), "level {level}: {said}");
            world.lua.set_gc_stress(GcStress::Off);
            world.lua.collect().expect("collected");
        }
        let Ok(Value::Number(ran)) = world.lua.global("ran") else { panic!("a count") };
        assert!(ran > 0.0 && ran <= count as f64, "{ran} of {count} ran");
    });
}

/// The same where native calls are nested as deep as they may be, or any calls: whether there is room for the host's
/// function has nothing to do with a finalizer that waits.
#[cfg(feature = "open")]
#[test]
fn a_finalizer_that_waits_takes_no_function_of_the_host_its_room() {
    for (limits, handles) in [(limits().with_call_depth(100), false), (Limits::DEFAULT, false), (Limits::DEFAULT, true)] {
        on_its_stack(limits, || {
            let world = &mut World::open(limits, HASHES[0]);
            let model = model(world);
            world.lua.set_gc_stress(GcStress::Full);
            let mut nest = |model: Value, levels: u32| {
                let given = world.exec(NESTED, &[model, Value::Number(levels.into()), Value::Boolean(handles)]);
                world.text(given.expect("errors are caught")[1])
            };
            let last = (20..=200).find(|levels| nest(Value::Nil, *levels) != "scripts").expect("an end");
            for levels in last - 10..=last + 10 {
                assert_eq!(nest(model, levels), nest(Value::Nil, levels), "{levels} levels");
            }
        });
    }
}

/// The host refuses something in a call before which finalizers ran: what it says is placed where it was called.
#[cfg(any(feature = "open", feature = "interpreter"))]
#[test]
fn what_the_host_refuses_after_finalizers_ran_is_placed_where_it_was_called() {
    let limits = limits().with_fuel_per_call(1 << 40).with_fuel_per_tick(1 << 40);
    on_its_stack(limits, || {
        let world = &mut World::open(limits, HASHES[0]);
        let model = model(world);
        world.lua.set_gc_stress(GcStress::Full);
        let count = Value::Number(50.0);
        let said = world.exec(REFUSING, &[model, count]).expect("it runs")[0];
        assert_eq!(world.text(said), "refusing:3: refused: text");
        world.lua.set_gc_stress(GcStress::Off);
        world.lua.collect().expect("collected");
        assert_eq!(world.lua.global("ran"), Ok(count));
    });
}

/// Functions give back all they are given, more than there was room for on the stack.
#[test]
fn functions_give_back_more_values_than_the_stack_had_room_for() {
    for (count, units) in [(3_u32, 16_u64), (600, 541), (1500, 1325)] {
        with(|world| {
            let ways = world.exec(PASSING, &[]).expect("it runs");
            assert_eq!(ways.len(), 3);
            for way in &ways {
                world.lua.pin(*way).expect("pinned");
            }
            let given: Vec<Value> = (1..=count).map(|i| Value::Number(i.into())).collect();
            world.lua.begin_tick();
            let before = world.lua.tick_fuel_left();
            for way in ways {
                assert_eq!(world.lua.call(way, &given), Ok(given.clone()), "{count}");
            }
            let spent = before - world.lua.tick_fuel_left();
            assert_eq!(spent, if cfg!(feature = "counts") { units } else { 0 }, "units for {count}");
        });
    }
}

/// The same where memory is short: there is room for them all, or the call ends with that limit.
#[test]
fn functions_that_give_back_more_values_than_fit_end_with_the_limit_on_memory() {
    let mut ended = [0; 2];
    for kilobytes in (128..=512).step_by(16) {
        let limits = limits().with_memory(kilobytes << 10);
        on_its_stack(limits, || {
            let world = &mut World::open(limits, HASHES[0]);
            let Ok(ways) = world.exec(PASSING, &[]) else { return };
            for way in &ways {
                world.lua.pin(*way).expect("pinned");
            }
            let given: Vec<Value> = (1..=6000_u32).map(|i| Value::Number(i.into())).collect();
            for way in ways {
                match world.lua.call(way, &given) {
                    Ok(values) => {
                        assert_eq!(values, given);
                        ended[0] += 1;
                    }
                    Err(error) => {
                        assert_eq!(error, Error::Limit(Limit::Memory));
                        ended[1] += 1;
                    }
                }
            }
        });
    }
    assert!(ended.iter().all(|count| *count > 0), "{ended:?}");
}

/// A finalizer that fails ends the call it runs in, and the others wait for the next. Which line it is said to fail at is
/// each engine's own, as is where it runs.
#[test]
fn an_error_of_a_finalizer_ends_the_call_that_is_under_way_and_no_later_one() {
    let fail = |vm: &mut Vm, before: usize, _: Option<TableId>| match before {
        0 => Err(vm.error("it fails")),
        _ => Ok(()),
    };
    with_objects(fail, |world, finalized| {
        let count = Value::Number(MANY as f64);
        let said = message(world.exec(FLEETING, &[count]));
        assert!(["it fails", "fleeting:3: it fails"].contains(&&*said), "{said}");
        assert!(finalized() < ROOM / HELD, "{} were finalized", finalized());
        assert_eq!(world.exec(FLEETING, &[count]), Ok(vec![count]));
        assert!(finalized() > MANY - ROOM / HELD, "{} were finalized", finalized());
    });
}

/// A finalizer of the host panics in the middle of a call, and the host goes on. (The interpreter does not.)
#[test]
fn a_caught_panic_of_a_finalizer_in_a_long_call_leaves_nothing_behind() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let panics = |_: &mut Vm, before: usize, _: Option<TableId>| {
        assert!(before > 0, "the first one panics");
        Ok(())
    };
    with_objects(panics, |world, finalized| {
        let count = Value::Number(MANY as f64);
        let mut fleeting = || world.exec(FLEETING, &[count]);
        assert!(catch_unwind(AssertUnwindSafe(&mut fleeting)).is_err());
        let after = fleeting();
        if cfg!(feature = "interpreter") {
            assert_eq!(message(after), "interpreter retired after a host callback panic");
        } else {
            assert_eq!(after, Ok(vec![count]));
            assert!(finalized() > MANY - ROOM / HELD, "{} were finalized", finalized());
        }
    });
}

/// The same over many short calls: objects made later are finalized and freed when that is due, many more than there is
/// room for. (The interpreter does not go on after a panic.)
#[cfg(not(feature = "interpreter"))]
#[test]
fn a_caught_panic_of_a_finalizer_keeps_no_later_finalizer_from_running() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    const CALLS: usize = 256;
    let panics = |_: &mut Vm, before: usize, _: Option<TableId>| {
        assert!(before > 0, "the first one panics");
        Ok(())
    };
    with_objects(panics, |world, finalized| {
        let made = Value::Number((MANY / CALLS) as f64);
        let mut fleeting = || world.exec(FLEETING, &[made]);
        let mut panics = || catch_unwind(AssertUnwindSafe(&mut fleeting)).is_err();
        assert!((0..CALLS).any(|_| panics()), "a finalizer runs");
        for call in 0..CALLS {
            assert_eq!(fleeting(), Ok(vec![made]), "call {call}");
        }
        assert!(finalized() > MANY - ROOM / HELD, "{} were finalized", finalized());
    });
}

/// A function of the host catches panics of what it calls, more in one call of the program than native calls may nest.
#[cfg(not(feature = "interpreter"))]
#[test]
fn panics_that_a_function_of_the_host_catches_leave_no_native_call_behind() {
    with(|world| {
        let times = Value::Number(500.0);
        assert_eq!(world.exec(GUARDED, &[times]), Ok(vec![times]));
    });
}

#[test]
fn coroutine_host_callback_panic_retires_state_matching_interpreter() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let retired = Error::Runtime {
        message: "interpreter retired after a host callback panic".to_owned(),
        traceback: Vec::new(),
    };

    let assert_retired = |world: &mut World, ok_fn: Value| {
        assert_eq!(world.lua.call(ok_fn, &[]), Err(retired.clone()));
        assert_eq!(world.lua.collect(), Err(retired.clone()));
        assert_eq!(world.lua.load(ALONE.0, ALONE.1.as_bytes()), Err(retired.clone()));
        assert_eq!(world.lua.global("math"), Err(retired.clone()));
        assert_eq!(world.lua.set_global("Mode", Value::Nil), Err(retired.clone()));
        assert_eq!(world.lua.string(b"after"), Err(retired.clone()));
        assert_eq!(world.lua.set_limits(limits()), Err(retired.clone()));
        assert_eq!(
            world
                .lua
                .with_budget(1_000, Limit::FuelPerCall, |vm| vm.new_table())
                .0,
            Err(retired.clone())
        );
        assert!(world.lua.vm().new_table().is_err());
        assert!(world.lua.vm().call(ok_fn, &[]).is_err());
    };

    // 1. Host callback panic inside `coroutine.create` + `coroutine.resume`.
    with(|world| {
        let Value::Table(coro_tbl) = world.lua.global("coroutine").expect("coroutine") else {
            panic!("coroutine table expected");
        };
        let create = world
            .lua
            .vm()
            .raw_get_field(coro_tbl, b"create")
            .expect("create");
        let resume = world
            .lua
            .vm()
            .raw_get_field(coro_tbl, b"resume")
            .expect("resume");
        let ok_fn = world
            .lua
            .function("ok_fn", Arc::new(|vm, _| vm.results(&[Value::Number(7.0)])))
            .expect("ok_fn");
        let boom = world
            .lua
            .function("boom", Arc::new(|_, _| panic!("coroutine.create boom")))
            .expect("boom");
        world.lua.pin(ok_fn).expect("pin ok_fn");
        let co = world.lua.call(create, &[boom]).expect("create")[0];
        world.lua.pin(co).expect("pin co");

        assert!(catch_unwind(AssertUnwindSafe(|| world.lua.call(resume, &[co]))).is_err());
        assert_retired(world, ok_fn);
    });

    // 2. Host callback panic inside `coroutine.wrap`.
    with(|world| {
        let Value::Table(coro_tbl) = world.lua.global("coroutine").expect("coroutine") else {
            panic!("coroutine table expected");
        };
        let wrap = world
            .lua
            .vm()
            .raw_get_field(coro_tbl, b"wrap")
            .expect("wrap");
        let ok_fn = world
            .lua
            .function("ok_fn", Arc::new(|vm, _| vm.results(&[Value::Number(7.0)])))
            .expect("ok_fn");
        let boom = world
            .lua
            .function("boom", Arc::new(|_, _| panic!("coroutine.wrap boom")))
            .expect("boom");
        world.lua.pin(ok_fn).expect("pin ok_fn");
        let wrapped = world.lua.call(wrap, &[boom]).expect("wrap")[0];
        world.lua.pin(wrapped).expect("pin wrapped");

        assert!(catch_unwind(AssertUnwindSafe(|| world.lua.call(wrapped, &[]))).is_err());
        assert_retired(world, ok_fn);
    });
}

/// The memory of all that is still in use.
#[cfg(any(feature = "open", feature = "interpreter"))]
fn held(world: &mut World) -> usize {
    world.lua.collect().expect("collected");
    world.lua.memory()
}

/// The evaluator takes memory for the code of a function when it first runs it, and compiled code takes none.
#[cfg(feature = "open")]
fn runs_as_compiled(world: &mut World, function: Value, arg: f64) -> bool {
    let before = held(world);
    assert_eq!(world.lua.call(function, &[Value::Number(arg)]), Ok(vec![Value::Number(arg + 1.0)]));
    held(world) == before
}

/// Loaded code gives functions of the program fewer values than the program does itself, and more: they run as compiled, and
/// cost what they do in the interpreter.
#[cfg(any(feature = "open", feature = "interpreter"))]
#[test]
fn functions_that_get_fewer_or_more_values_than_from_the_program_stay_compiled() {
    let given = [
        ("count", ["0", "1", "3", "9"]),
        ("sum", ["0", "1", "6", "45"]),
        ("listed", ["", "11", "112233", "112233445566778899"]),
        ("bound", ["none none", "1 none", "1 3", "1 3"]),
        ("tagged", ["tag", "tag 1", "tag 1 2 3", "tag 1 2 3 4 5 6 7 8 9"]),
        ("passed", ["0 none none", "1 1 none", "3 1 3", "9 1 3"]),
        ("empty", ["0", "1 1", "3 1 2 3", "9 1 2 3 4 5 6 7 8 9"]),
    ];
    let call = "local ways, name, count = ...
        local texts = { ways[name](unpack({ 1, 2, 3, 4, 5, 6, 7, 8, 9 }, 1, count)) }
        for i, value in ipairs(texts) do texts[i] = tostring(value) end
        return table.concat(texts, ' ')";
    with(|world| {
        // The evaluator has the code of the copy, and what the calls need besides.
        let [ways, copy] = [VARIED, ("copy", VARIED.1)].map(|script| world.exec(script, &[]).expect("it runs")[0]);
        let call = world.lua.load("call", call.as_bytes()).expect("a chunk");
        for value in [ways, copy, call] {
            world.lua.pin(value).expect("pinned");
        }
        for (name, expected) in given {
            let way = world.lua.string(name.as_bytes()).expect("a string");
            world.lua.pin(way).expect("pinned");
            let [_, before, after] = [copy, copy, ways].map(|ways| {
                world.lua.begin_tick();
                let fuel = world.lua.tick_fuel_left();
                for (count, expected) in [0.0, 1.0, 3.0, 9.0].into_iter().zip(expected) {
                    let text = world.lua.call(call, &[ways, way, Value::Number(count)]).expect("it runs")[0];
                    assert_eq!(world.text(text), expected, "{name} of {count}");
                }
                let spent = fuel - world.lua.tick_fuel_left();
                world.lua.collect().expect("collected");
                (world.lua.memory(), spent)
            });
            assert_eq!(before, after, "{name} runs in the evaluator");
        }
    });
}

/// Runs a test with each kind of host that has loaders of its own. Those of the library load nothing in a program that
/// is closed.
fn with_loaders(test: impl Fn(&mut World) + Send + Sync) {
    for prepares in [true, false] {
        if !prepares && !cfg!(any(feature = "interpreter", feature = "open")) {
            continue;
        }
        on_its_stack(limits(), || {
            let mut world = World::over("loaders", limits(), HASHES[0]);
            open_loaders(&mut world.lua, prepares).expect("the loaders");
            test(&mut world);
        });
    }
}

/// Where `replaced.lua` finds the functions of the host.
const PLACES: [&str; 4] = ["global", "field", "variable", "argument"];
/// The functions, and what the program finds where another one is.
const HOSTS_OWN: [(&str, &str); 3] = [("where", "not other5"), ("asks", "not other9"), ("runs", "not other9")];

/// Runs a source after `replaced.lua` in the same world: it has the script's `ways`, and the `given`, `held` and `keep` that
/// only loaded code gets at.
#[cfg(any(feature = "interpreter", feature = "open"))]
fn run_after(world: &mut World, ways: Value, text: &str) -> Vec<Value> {
    world.exec(("after", &format!("local ways, given, held, keep = ..., Rest() {text}")), &[ways]).expect("it runs")
}

/// Calls one of the ways of `replaced.lua`, those that take a function with the one that a source gives.
#[cfg(any(feature = "interpreter", feature = "open"))]
fn called(world: &mut World, ways: Value, way: &str, function: &str) -> String {
    let call = format!("if ways['{way}'] then return ways['{way}']() end return given['{way}']({function})");
    let given = run_after(world, ways, &call);
    world.text(given[0])
}

#[test]
fn functions_that_a_chunk_puts_in_place_of_the_hosts_are_its_own() {
    with_loaders(|world| {
        let own = world.instance(SHADOWED);
        let chunk = world.lua.load(SHADOWED.0, SHADOWED.1.as_bytes()).expect("the chunk");
        let other = own_globals(&mut world.lua.vm()).expect("globals");
        world.lua.set_env(chunk, other).expect("set");
        let given = world.lua.call(chunk, &[]).expect("it runs");
        let given: Vec<String> = given.into_iter().map(|value| match value {
            Value::Number(n) => n.to_string(),
            text => world.text(text),
        }).collect();
        assert_eq!(given, ["scripts", "part", "3", "scripts/deeper", "scripts/part", "1", "12"]);
        assert_ne!(own, other);
    });
}

#[test]
fn the_hosts_own_loaders_and_texts_are_what_the_program_was_told() {
    with_loaders(|world| {
        let ways = world.exec(REPLACED, &[]).expect("the chunk runs")[0];
        let Value::Table(ways) = ways else { panic!("a table") };
        for (name, _) in HOSTS_OWN {
            for place in &PLACES[..3] {
                let way = world.lua.vm().raw_get_field(ways, format!("{place} {name}").as_bytes()).expect("a way");
                let given = world.lua.call(way, &[]).expect("it runs");
                assert_eq!(world.text(given[0]), "as told", "{place} {name}");
            }
        }
    });
}

/// What takes the place of a function of the host is called as what it is: a function of loaded code, or another of the
/// host's, wherever the program looks for it.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn a_function_in_place_of_one_of_the_hosts_is_called_as_what_it_is() {
    let others = [
        "function() return 'other' end",
        "function() return { name = 'other', size = 9 } end",
        "function() return { size = 9, name = 'other' } end",
    ];
    for ((name, expected), lua) in HOSTS_OWN.into_iter().zip(others) {
        for other in [lua, "Other"] {
            for place in PLACES {
                with_loaders(|world| {
                    let given: HostFunction = match name {
                        "where" => Arc::new(|vm, _| vm.new_string(b"other").and_then(|text| vm.results(&[text]))),
                        _ => Arc::new(|vm, _| {
                            let (made, text) = (vm.new_table()?, vm.new_string(b"other")?);
                            vm.raw_set_field(made, b"size", Value::Number(9.0))?;
                            vm.raw_set_field(made, b"name", text)?;
                            vm.results(&[Value::Table(made)])
                        }),
                    };
                    let given = world.lua.function("Other", given).expect("a function");
                    world.lua.set_global("Other", given).expect("a global");
                    let ways = world.exec(REPLACED, &[]).expect("the chunk runs")[0];
                    world.lua.pin(ways).expect("pinned");
                    let global = match name { "where" => "Folder", "asks" => "require", _ => "dofile" };
                    let change = match place {
                        "global" => format!("{global} = {other}"),
                        "field" => format!("held.{name} = {other}"),
                        "variable" => format!("local where, asks, runs = Folder, require, dofile {name} = {other} keep(where, asks, runs)"),
                        _ => String::new(),
                    };
                    run_after(world, ways, &change);
                    let way = format!("{place} {name}");
                    assert_eq!(called(world, ways, &way, other), expected, "{way}: {other}");
                });
            }
        }
    }
}

/// The host itself may change its mind as well: before the program runs that is what it is told of, later a change.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn a_function_that_the_host_replaces_by_another_is_called_as_what_it_is() {
    with_loaders(|world| {
        let other: HostFunction = Arc::new(|vm, _| vm.new_string(b"other").and_then(|text| vm.results(&[text])));
        let other = world.lua.function("Folder", other).expect("a function");
        let first = world.lua.global("Folder").expect("a global");
        world.lua.pin(first).expect("pinned");
        world.lua.set_global("Folder", other).expect("a global");
        world.lua.set_global("Folder", first).expect("a global");
        #[cfg(feature = "open")]
        world.lua.explain(true);
        let ways = world.exec(REPLACED, &[]).expect("the chunk runs")[0];
        world.lua.pin(ways).expect("pinned");
        assert_eq!(called(world, ways, "global where", "nil"), "as told");
        #[cfg(feature = "open")]
        assert_eq!(world.lua.explained(), [""; 0]);
        world.lua.set_global("Folder", other).expect("a global");
        assert_eq!(called(world, ways, "global where", "nil"), "not other5");
        world.lua.set_global("Folder", first).expect("a global");
        assert_eq!(called(world, ways, "global where", "nil"), "as told");
        #[cfg(feature = "open")]
        {
            let told = world.lua.explained();
            let how = "global `Folder` was a function of the host, set to a function by the host; ";
            assert!(told.len() == 1 && told[0].starts_with(how), "{told:?}");
        }
    });
}

/// A host's function that gives something else than the program was told.
#[cfg(any(feature = "interpreter", feature = "open"))]
fn another(world: &mut World, gives_text: bool) -> Value {
    let given: HostFunction = match gives_text {
        true => Arc::new(|vm, _| vm.new_string(b"other").and_then(|text| vm.results(&[text]))),
        false => Arc::new(|vm, _| {
            let (made, text) = (vm.new_table()?, vm.new_string(b"other")?);
            vm.raw_set_field(made, b"size", Value::Number(9.0))?;
            vm.raw_set_field(made, b"name", text)?;
            vm.results(&[Value::Table(made)])
        }),
    };
    world.lua.function("Other", given).expect("a function")
}

/// Where the host leaves the library's own loaders until the program ran, a function that it puts there later is another:
/// also if a script took the library's away before that.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn a_function_of_the_host_in_place_of_the_librarys_is_called_as_what_it_is_once_the_program_ran() {
    let cases = [("require", "asks"), ("dofile", "runs")];
    for ((global, way), between) in cases.into_iter().flat_map(|case| [(case, false), (case, true)]) {
        on_its_stack(limits(), || {
            let world = &mut World::over("loaders", limits(), HASHES[0]);
            let ways = world.exec(REPLACED, &[]).expect("the chunk runs")[0];
            world.lua.pin(ways).expect("pinned");
            let [of_global, of_argument] = ["global", "argument"].map(|from| format!("{from} {way}"));
            assert_eq!(called(world, ways, &of_global, "nil"), "as told");
            if between {
                world.exec(("between", &format!("{global} = nil")), &[]).expect("it runs");
            }
            let other = another(world, false);
            world.lua.set_global(global, other).expect("a global");
            assert_eq!(called(world, ways, &of_global, "nil"), "not other9", "{global}, {between}");
            assert_eq!(called(world, ways, &of_argument, global), "not other9", "{global}, {between}");
        });
    }
}

/// Before the program runs the host may change its mind in any way: what it took away again is not the function that it
/// told of, whoever finds it elsewhere.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn a_function_that_the_host_took_away_again_is_none_that_it_told_of() {
    for between in ["nothing", "a function of a script", "another function of the host"] {
        with_loaders(|world| {
            let own = world.lua.global("Folder").expect("a global");
            world.lua.pin(own).expect("pinned");
            let other = another(world, true);
            world.lua.set_global("Folder", other).expect("a global");
            world.lua.set_global("Other", other).expect("a global");
            let between = match between {
                "nothing" => Value::Nil,
                "a function of a script" => world.lua.load("late", b"return 'late'").expect("a chunk"),
                _ => another(world, true),
            };
            world.lua.set_global("Folder", between).expect("a global");
            world.lua.set_global("Folder", own).expect("a global");
            let ways = world.exec(REPLACED, &[]).expect("the chunk runs")[0];
            world.lua.pin(ways).expect("pinned");
            assert_eq!(called(world, ways, "argument where", "Other"), "not other5");
            assert_eq!(called(world, ways, "argument where", "Folder"), "as told");
            assert_eq!(called(world, ways, "global where", "nil"), "as told");
        });
    }
}

/// The same function may be there by two names: what becomes of one is nothing to the other.
#[cfg(feature = "open")]
#[test]
fn a_function_that_the_host_has_by_two_names_is_the_one_it_told_of_as_long_as_one_is_left() {
    with_loaders(|world| {
        let own = world.lua.global("Folder").expect("a global");
        world.lua.set_global("Where", own).expect("a global");
        for _ in 0..2 {
            let other = another(world, true);
            world.lua.set_global("Folder", other).expect("a global");
        }
        world.lua.set_global("Folder", own).expect("a global");
        world.lua.set_global("Folder", Value::Nil).expect("a global");
        let given = "return function(own) return own() == 'scripts' end";
        let same = world.exec(("same", given), &[]).expect("it runs")[0];
        world.lua.set_global("Same", same).expect("a global");
        assert_eq!(world.exec(("asks", "return Same(Where)"), &[]), Ok(vec![Value::Boolean(true)]));
        world.lua.explain(true);
        world.lua.set_global("Where", own).expect("a global");
        assert_eq!(world.lua.explained(), [""; 0]);
    });
}

/// The program's own code may run before any call: as a finalizer. From then on another function is a change as well.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn a_function_that_the_host_replaces_after_a_finalizer_ran_is_called_as_what_it_is() {
    with_loaders(|world| {
        let finalizer = world.lua.load(REPLACED.0, REPLACED.1.as_bytes()).expect("the chunk");
        {
            let vm = &mut world.lua.vm();
            let meta = vm.new_table().expect("a table");
            vm.raw_set_field(meta, b"__gc", finalizer).expect("a finalizer");
            vm.userdata((), Some(meta), 0).expect("userdata");
        }
        world.lua.collect().expect("collected");
        let own = world.lua.global("Folder").expect("a global");
        world.lua.pin(own).expect("pinned");
        let other = another(world, true);
        world.lua.set_global("Folder", other).expect("a global");
        let given = "local given = Rest() return given['argument where'](...)";
        let given = [other, own].map(|function| {
            world.lua.pin(function).expect("pinned");
            let text = world.exec(("after", given), &[function]).expect("it runs")[0];
            world.text(text)
        });
        assert_eq!(given, ["not other5", "as told"]);
    });
}

/// What the host could not store for want of memory is nothing that it told of.
#[cfg(feature = "open")]
#[test]
fn a_function_that_the_host_failed_to_store_is_none_that_it_told_of() {
    let limits = limits().with_memory(4 << 20);
    on_its_stack(limits, || {
        let mut lua = interpreter(limits, Keys { hash: HASHES[0], random: 7 }, "loaders");
        let other: HostFunction = Arc::new(|vm, _| vm.new_string(b"other").and_then(|text| vm.results(&[text])));
        let other = lua.function("Other", other).expect("a function");
        lua.pin(other).expect("pinned");
        // There is room for the name then, and not for all that is known of the program, which the first store asks for.
        // What is alive may go a quarter beyond the limit until the next collection.
        let mut texts = Vec::new();
        while lua.memory() + (2 << 10) < 5 << 20 {
            let text = lua.string(format!("{:1000}", texts.len()).as_bytes()).expect("a string");
            lua.pin(text).expect("pinned");
            texts.push(text);
        }
        assert!(lua.set_global("Folder", other).is_err(), "there was room for it");
        assert_eq!(lua.global("Folder"), Ok(Value::Nil));
        for text in texts {
            lua.unpin(text).expect("unpinned");
        }
        lua.collect().expect("collected");
        let world = &mut World::of(lua);
        world.lua.set_global("Other", other).expect("a global");
        open_loaders(&mut world.lua, true).expect("the loaders");
        let ways = world.exec(REPLACED, &[]).expect("the chunk runs")[0];
        world.lua.pin(ways).expect("pinned");
        assert_eq!(called(world, ways, "argument where", "Other"), "not other5");
        assert_eq!(called(world, ways, "argument where", "Folder"), "as told");
    });
}

/// Some code may run before the host has all of its functions. That may have met others there, so that those which come
/// then are none that the host told of, and what was compiled for these is not what runs.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn functions_that_the_host_sets_after_some_code_ran_are_called_as_what_they_are() {
    on_its_stack(limits(), || {
        let world = &mut World::over("loaders", limits(), HASHES[0]);
        world.exec(("early", "return Folder"), &[]).expect("it runs");
        open_loaders(&mut world.lua, true).expect("the loaders");
        let ways = world.exec(REPLACED, &[]).expect("the chunk runs")[0];
        world.lua.pin(ways).expect("pinned");
        assert_eq!(called(world, ways, "global where", "nil"), "as told");
        let other = another(world, true);
        world.lua.set_global("Folder", other).expect("a global");
        for way in ["global where", "argument where"] {
            assert_eq!(called(world, ways, way, "Folder"), "not other5", "{way}");
        }
    });
}

/// The functions stay compiled as long as each place holds the function of the host that it held from the start, also when
/// loaded code took it away or stored it itself; and cost what they do in the interpreter.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn what_calls_the_hosts_own_functions_stays_compiled() {
    with_loaders(|world| {
        #[cfg(feature = "open")]
        world.lua.explain(true);
        // The evaluator has the code of the copy.
        let [copy, own] = [("copy", REPLACED.1), REPLACED].map(|script| {
            let ways = world.exec(script, &[]).expect("it runs")[0];
            world.lua.pin(ways).expect("pinned");
            let again = "keep(Folder, require, dofile)
                held.where, held.asks, held.runs = Folder, require, dofile
                Folder, require, dofile = held.where, held.asks, held.runs";
            run_after(world, ways, again);
            // What only loaded code gets at is that of the last script.
            let rest = world.lua.global("Rest").expect("a global");
            world.lua.pin(rest).expect("pinned");
            (ways, rest)
        });
        for place in PLACES {
            for (name, _) in HOSTS_OWN {
                let global = match name { "where" => "Folder", "asks" => "require", _ => "dofile" };
                let way = format!("{place} {name}");
                let [_, before, after] = [copy, copy, own].map(|(ways, rest)| {
                    world.lua.set_global("Rest", rest).expect("a global");
                    world.lua.begin_tick();
                    let fuel = world.lua.tick_fuel_left();
                    assert_eq!(called(world, ways, &way, global), "as told", "{way}");
                    let spent = fuel - world.lua.tick_fuel_left();
                    world.lua.collect().expect("collected");
                    (world.lua.memory(), spent)
                });
                assert_eq!(before, after, "{way} runs in the evaluator");
            }
        }
        #[cfg(feature = "open")]
        assert_eq!(world.lua.explained(), [""; 0]);
    });
}

/// Runs a test with a program that asks its host for files whose names only a run knows, and with what the host's loader was
/// asked for so far.
#[cfg(any(feature = "interpreter", feature = "open"))]
fn with_names_known_in_part(test: impl Fn(&mut World, TableId, &Mutex<Vec<String>>) + Send + Sync) {
    with_loaders(|world| {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let noted = asked.clone();
        world.lua.set_loader(move |name: &engine::ModuleName| {
            let name = name.to_string();
            let mut files = PARTS.iter().chain(&LATER);
            let found = files.find(|(path, _)| *path == name).map(|(_, text)| text.as_bytes().to_vec());
            noted.lock().expect("the names").push(name);
            found
        });
        #[cfg(feature = "open")]
        world.lua.explain(true);
        let first = world.lua.string(b"alpha").expect("a string");
        let ways = world.exec(PARTLY, &[first]).expect("the chunk runs")[0];
        world.lua.pin(ways).expect("pinned");
        let Value::Table(ways) = ways else { panic!("a table") };
        test(world, ways, &asked);
        #[cfg(feature = "open")]
        assert_eq!(world.lua.explained(), [""; 0]);
    });
}

/// Files are part of the program where it knows how their names begin: they run as compiled, and nobody else is asked for
/// them.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn files_whose_names_the_program_knows_in_part_run_as_compiled() {
    with_names_known_in_part(|world, ways, asked| {
        for way in ["runs", "asks", "keeps", "tries"] {
            let function = world.lua.vm().raw_get_field(ways, way.as_bytes()).expect("a way");
            let name = world.lua.string(b"beta").expect("a string");
            world.lua.pin(name).expect("pinned");
            let load = |world: &mut World| {
                let Value::Table(made) = world.lua.call(function, &[name]).expect("it runs")[0] else { panic!("a table") };
                let [name, step, count] = ["name", "step", "count"].map(|field| {
                    world.lua.vm().raw_get_field(made, field.as_bytes()).expect("a field")
                });
                assert_eq!(world.text(name), "beta");
                (step, count)
            };
            let before = held(world);
            load(world);
            if way != "asks" {
                assert_eq!(held(world), before, "{way}: the code of the file runs in the evaluator");
            }
            let (step, count) = load(world);
            for function in [step, count] {
                world.lua.pin(function).expect("pinned");
            }
            for n in [1.0, 2.0] {
                assert_eq!(world.lua.call(step, &[Value::Number(n)]), Ok(vec![Value::Number(n + 1.0)]));
                assert_eq!(world.lua.call(count, &[]), Ok(vec![Value::Number(n)]), "{way}");
            }
            #[cfg(feature = "open")]
            assert!(runs_as_compiled(world, step, 5.0), "{way}");
            let (_, count) = load(world);
            let expected = if way == "asks" { if cfg!(feature = "open") { 3.0 } else { 2.0 } } else { 0.0 };
            assert_eq!(world.lua.call(count, &[]), Ok(vec![Value::Number(expected)]), "{way}");
        }
        #[cfg(feature = "open")]
        assert_eq!(*asked.lock().expect("the names"), [""; 0]);
        #[cfg(not(feature = "open"))]
        let _ = asked;
    });
}

/// The code of a file spends as much where it was compiled as where the evaluator runs it, and takes no memory for good.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn a_file_costs_the_same_compiled_and_loaded() {
    with_names_known_in_part(|world, _, _| {
        let text = "local name = ... local made = dofile(name) made.step(1) made.step(2) return made.count()";
        let call = world.lua.load("call", text.as_bytes()).expect("a chunk");
        world.lua.pin(call).expect("pinned");
        let [compiled, loaded] = ["scripts/sub_alpha", "scripts/cub_alpha"].map(|path| {
            let path = world.lua.string(path.as_bytes()).expect("a string");
            world.lua.pin(path).expect("pinned");
            [(); 2].map(|()| {
                world.lua.begin_tick();
                let fuel = world.lua.tick_fuel_left();
                assert_eq!(world.lua.call(call, &[path]), Ok(vec![Value::Number(2.0)]));
                let spent = fuel - world.lua.tick_fuel_left();
                world.lua.collect().expect("collected");
                (spent, world.lua.memory())
            })
        });
        assert_eq!(compiled[0], compiled[1], "it runs in the evaluator");
        assert_eq!(compiled[0].0, loaded[0].0);
    });
}

/// Whatever becomes of a name, the file by just that name is run: one that nobody compiled though it begins so, and any that
/// a metamethod names instead.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn the_file_that_is_run_is_the_one_that_was_named_whatever_was_expected() {
    let other = |path: &str| {
        // Handles the first `..` with an object that handles the second one, so that nothing is left of what was known.
        format!("setmetatable({{}}, {{ __concat = function() return setmetatable({{}}, {{ __concat = function() return '{path}' end }}) end }})")
    };
    let part = |path: &str| format!("setmetatable({{}}, {{ __concat = function(before) return '{path}' end }})");
    let cases = [
        ("'new'".to_owned(), "new"),
        ("'alpha'".to_owned(), "alpha"),
        (other("scripts/apart"), "apart"),
        (other("scripts/part"), "part"),
        (other("scripts/sub_beta"), "beta"),
        (part("/apart"), "apart"),
        (part("/part"), "part"),
        (part("/sub_beta"), "beta"),
    ];
    with_names_known_in_part(|world, ways, _| {
        for way in ["runs", "keeps", "tries", "asks"] {
            for (name, expected) in &cases {
                // Both forms of a path name the same file.
                let text = format!("local ways = ... return ways.{way}({name}).name");
                let text = if way == "asks" { text.replace("'/", "'.").replace("scripts/", "scripts.") } else { text };
                let given = world.exec(("new", &text), &[Value::Table(ways)]).expect("it runs");
                assert_eq!(world.text(given[0]), *expected, "{text}");
            }
        }
    });
}

/// A program runs out of memory and leaves an object whose finalizer calls a function of the host. Then the host loads
/// something, which takes a collection and spends no fuel: so none of the program's code runs. What the next call gives is
/// returned, and how often the finalizer had run after that and after one more.
fn calls_after_a_load_that_collected(finalizer: fn(&mut Vm) -> Result<usize, LuaError>) -> (Result<Vec<Value>, Error>, [usize; 2]) {
    let limits = limits().with_memory(4 << 20).with_fuel_per_call(1 << 30).with_fuel_per_tick(1 << 32);
    let mut found = (Ok(Vec::new()), [0; 2]);
    on_its_stack(limits, || {
        let world = &mut World::open(limits, HASHES[0]);
        let ran = Arc::new(Mutex::new(0));
        let count = ran.clone();
        let make: HostFunction = Arc::new(move |vm, _| {
            *count.lock().expect("the count") += 1;
            finalizer(vm)
        });
        let make = world.lua.function("Make", make).expect("a function");
        world.lua.set_global("Make", make).expect("a global");
        assert_eq!(world.exec(HOARDING, &[]), Err(Error::Limit(Limit::Memory)));
        let deep = world.lua.load(DEEP.0, DEEP.1.as_bytes()).expect("a chunk");
        world.lua.pin(deep).expect("pinned");
        let ran = || *ran.lock().expect("the count");
        assert_eq!(ran(), 0, "it ran while the host loaded something");
        found.0 = world.lua.call(deep, &[Value::Number(1.0)]);
        found.1[0] = ran();
        world.lua.call(deep, &[Value::Number(1.0)]).expect("nothing is in the way of this one");
        found.1[1] = ran();
    });
    found
}

#[test]
fn a_finalizer_waits_while_the_host_loads_something_and_runs_in_the_next_call() {
    let found = calls_after_a_load_that_collected(|_| Ok(0));
    assert_eq!(found, (Ok(vec![Value::Boolean(true), Value::Number(1.0)]), [1, 1]));
}

#[cfg(feature = "counts")]
#[test]
fn a_finalizer_that_never_ends_takes_the_fuel_of_the_call_after_a_load() {
    let found = calls_after_a_load_that_collected(|vm| {
        loop {
            vm.charge_fuel(1 << 20)?;
        }
    });
    assert_eq!(found, (Err(Error::Limit(Limit::FuelPerCall)), [1, 1]));
}

/// Runs a test with the program that asks for the calls under way.
fn with_traces(test: impl FnOnce(&mut World) + Send) {
    on_its_stack(limits(), || test(&mut World::over("traces", limits(), HASHES[0])));
}

/// What the program sees after calls the host kept to itself, whose error or panic is named by `how`: nothing of them.
fn sees_only_calls_under_way(world: &mut World, how: &str) {
    let how = world.lua.string(how.as_bytes()).expect("a string");
    let given = world.exec(TRACES, &[how]).expect("it runs");
    let seen: Vec<String> = given.iter().map(|text| world.text(*text)).collect();
    let calls = "stack traceback:\n\ttraces:";
    let main = "\n\ttraces:20: in main chunk";
    assert_eq!(seen[0], format!("2 calls\n{calls}12: in function <traces:9>{}", main.replace("20", "17")));
    assert_eq!(seen[1], format!("traces:18: its own\n{calls}18: in function <traces:18>{}", main.replace("20", "18")));
    assert_eq!(seen[2], format!("2 calls\n{calls}12: in function 'seen'{main}"));
}

#[test]
fn nobody_sees_the_calls_of_an_error_that_the_host_kept() {
    with_traces(|world| sees_only_calls_under_way(world, "raises"));
}

#[test]
fn a_handler_sees_no_calls_the_host_made_that_the_error_ended() {
    with_traces(|world| {
        let given = world.exec(PASSED, &[]).expect("it runs");
        let expected = "passed:2: inner\nstack traceback:\n\tpassed:3: in function <passed:3>\n\tpassed:4: in main chunk";
        assert_eq!(world.text(given[0]), expected);
    });
}

#[test]
fn the_host_is_told_of_all_calls_its_error_came_through_and_of_no_others() {
    with_traces(|world| {
        for (how, said, lines) in [("passed", "ends:5: inner", &["ends:5", "ends:11", "ends:16"][..]), ("own", "ends:13: its own", &["ends:13", "ends:16"])] {
            let how = world.lua.string(how.as_bytes()).expect("a string");
            for _ in 0..2 {
                let Err(Error::Runtime { message, traceback }) = world.exec(ENDS, &[how]) else { panic!("an error") };
                assert_eq!((&*message, &*traceback), (said, &lines.iter().map(|line| (*line).to_owned()).collect::<Vec<_>>()[..]));
            }
        }
    });
}

/// The host catches a panic of its own code that calls of the program were in the middle of, and goes on: nothing is left
/// of them. (The interpreter does not go on after a panic.)
#[cfg(not(feature = "interpreter"))]
mod after_a_panic {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    /// Whether what the host does panics.
    fn unwinds<T>(work: impl FnOnce() -> T) -> bool {
        catch_unwind(AssertUnwindSafe(work)).is_err()
    }

    /// The function of a script, pinned.
    fn loaded(world: &mut World, (name, text): Script) -> Value {
        let chunk = world.lua.load(name, text.as_bytes()).expect("a chunk");
        world.lua.pin(chunk).expect("pinned");
        chunk
    }

    /// A global that a script sets.
    fn set(world: &mut World, script: Script, name: &str) -> Value {
        world.exec(script, &[]).expect("it runs");
        world.lua.global(name).expect("a global")
    }

    /// A function that a script returns, pinned.
    fn made(world: &mut World, script: Script) -> Value {
        let function = world.exec(script, &[]).expect("it runs")[0];
        world.lua.pin(function).expect("pinned");
        function
    }

    fn retired() -> Error {
        Error::Runtime {
            message: "interpreter retired after a host callback panic".to_owned(),
            traceback: Vec::new(),
        }
    }

    #[test]
    fn calls_nest_as_deep_as_before_in_the_same_function_of_the_host() {
        with(|world| {
            let [failing, deep] = [FAILING, DEEP].map(|script| loaded(world, script));
            // The first depth there is no room for.
            let room = move |vm: &mut Vm| {
                (100..300).find(|n| vm.call(deep, &[Value::Number(f64::from(*n))]).expect("it runs")[0] == Value::Boolean(false))
            };
            let both: HostFunction = Arc::new(move |vm, _| {
                let before = room(vm);
                for time in 0..500 {
                    assert!(panics(vm, failing), "call {time} got to the end of the program");
                }
                assert!(before.is_some());
                assert_eq!(room(vm), before);
                Ok(0)
            });
            let both = world.lua.function("both", both).expect("a function");
            assert_eq!(world.lua.call(both, &[]), Ok(vec![]));
        });
    }

    #[test]
    fn nobody_sees_the_calls_that_were_under_way() {
        with_traces(|world| sees_only_calls_under_way(world, "panics"));
    }

    #[test]
    fn an_error_the_host_kept_before_is_the_one_it_passes_on() {
        with(|world| {
            let failing = loaded(world, FAILING);
            let raise = world.lua.global("error").expect("a function");
            let both: HostFunction = Arc::new(move |vm, _| {
                let word = vm.new_string(b"kept for later")?;
                let kept = vm.call(raise, &[word]);
                assert!(panics(vm, failing));
                kept?;
                Ok(0)
            });
            let both = world.lua.function("both", both).expect("a function");
            assert_eq!(message(world.lua.call(both, &[])), "kept for later");
        });
    }

    #[test]
    fn the_memory_of_texts_that_were_put_together_is_free_again() {
        const LINE: usize = 1 << 20;
        let limits = limits().with_memory(16 << 20);
        on_its_stack(limits, || {
            let world = &mut World::open(limits, HASHES[0]);
            world.lua.set_print(Box::new(|_| panic!("nobody prints")));
            world.lua.collect().expect("collected");
            let before = world.lua.memory();
            for line in 0..64 {
                assert!(unwinds(|| world.exec(LINES, &[Value::Number(LINE as f64)])), "line {line} has no room");
            }
            world.lua.collect().expect("collected");
            assert!(world.lua.memory() < before + LINE, "{} bytes after {before}", world.lua.memory());
        });
    }

    #[test]
    fn a_module_can_be_asked_for_again() {
        with(|world| {
            let fails = Arc::new(AtomicBool::new(true));
            let first = fails.clone();
            let make: HostFunction = Arc::new(move |_, _| {
                assert!(!first.swap(false, Ordering::Relaxed), "the first time it fails");
                Ok(0)
            });
            let make = world.lua.function("Make", make).expect("a function");
            world.lua.set_global("Make", make).expect("a global");
            let load = set(world, MAKING, "Load");
            assert!(unwinds(|| world.lua.call(load, &[])));
            let given = world.lua.call(load, &[]).expect("the module runs");
            assert_eq!(world.text(given[0]), "made");
        });
    }

    /// A loop holds the items of its list by itself while the host is told of what it reads: they would be gone.
    #[test]
    fn a_state_whose_observer_of_reads_panicked_retires() {
        with(|world| {
            let go = set(world, LISTS, "RaiseAll");
            let told = Arc::new(AtomicUsize::new(0));
            let count = told.clone();
            let observer = Arc::new(move |_: TableId, name: &[u8]| {
                assert!(name != b"Mode" || count.fetch_add(1, Ordering::Relaxed) != 100, "that is too much");
            });
            let globals = world.lua.globals();
            world.lua.vm().observe_missing_reads(&[globals], Some(observer)).expect("observed");
            assert_eq!(world.lua.call(go, &[]), Ok(vec![Value::Number(64.0)]));
            assert!(unwinds(|| world.lua.call(go, &[])));
            assert_eq!(world.lua.call(go, &[]), Err(retired()));
        });
    }

    /// A value of the host that panics when it is dropped.
    struct Fragile(Arc<AtomicBool>);

    impl Drop for Fragile {
        fn drop(&mut self) {
            assert!(!self.0.swap(false, Ordering::Relaxed), "it breaks");
        }
    }

    #[test]
    fn a_state_whose_collection_ended_in_the_middle_retires() {
        let collects: [fn(&mut World) -> Result<(), Error>; 2] =
            [|world| world.lua.collect(), |world| world.exec(FLEETING, &[Value::Number(1.0)]).map(drop)];
        for collect in collects {
            with(|world| {
                let breaks = Arc::new(AtomicBool::new(true));
                world.lua.vm().userdata(Fragile(breaks.clone()), None, 0).expect("an object");
                world.lua.set_gc_stress(GcStress::Full);
                assert!(unwinds(|| collect(world)));
                assert_eq!(collect(world), Err(retired()));
                assert!(!breaks.load(Ordering::Relaxed));
            });
        }
    }

    #[cfg(feature = "open")]
    #[test]
    fn the_program_stays_compiled_where_xpcall_was_to_record_its_calls() {
        with(|world| {
            let step = made(world, STEPS);
            assert!(runs_as_compiled(world, step, 1.0));
            let fails = "xpcall(Fail, debug.traceback)";
            for text in [fails.to_owned(), format!("Attempt(function() {fails} end)"), format!("After(function() {fails} end, Double)")] {
                let ended = unwinds(|| world.exec(("new", &text), &[]).map(drop));
                assert_eq!(ended, text == fails, "{text}");
                assert!(runs_as_compiled(world, step, 1.0), "after {text}");
            }
        });
    }

    /// `print` calls a function that the compiled code around it vouches for. That is over with the panic: a call that
    /// gives a function what it was not compiled for is looked at.
    #[cfg(feature = "open")]
    #[test]
    fn nobody_vouches_for_the_calls_that_come_after() {
        with(|world| {
            let show = set(world, SIGNS, "Show");
            let twice = world.lua.global("Twice").expect("a function");
            world.lua.set_print(Box::new(|_| panic!("nobody prints")));
            let text = world.lua.string(b"21").expect("a string");
            world.lua.pin(text).expect("pinned");
            let both: HostFunction = Arc::new(move |vm, _| {
                assert!(panics(vm, show));
                let given = vm.call(twice, &[text])?;
                vm.results(&given)
            });
            let both = world.lua.function("both", both).expect("a function");
            assert_eq!(world.lua.call(both, &[]), Ok(vec![Value::Number(42.0)]));
            assert!(unwinds(|| world.lua.call(show, &[])));
            assert_eq!(world.lua.call(twice, &[text]), Ok(vec![Value::Number(42.0)]));
        });
    }

    /// A lent host function that panics mid-call must be returned cleanly by its drop guard, and one that
    /// clears its global/table bindings, collects, installs and calls a replacement, and then panics must
    /// leave the replacement intact and drop its own closure once the call unwinds and collects.
    #[test]
    fn a_host_function_that_panics_returns_its_slot_or_preserves_its_replacement() {
        for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
            with(|world| {
                world.lua.set_gc_stress(stress);

                // 1. Direct panic without replacement: the same host function must stay callable afterward.
                let should_panic = Arc::new(AtomicBool::new(true));
                let flag = should_panic.clone();
                let flaky: HostFunction = Arc::new(move |vm, args| {
                    let x = vm.check_number(args, 0)?;
                    assert!(!flag.swap(false, Ordering::Relaxed), "intentional host panic");
                    vm.results(&[Value::Number(x + 1.0)])
                });
                let flaky = world.lua.function("flaky", flaky).expect("a function");
                world.lua.pin(flaky).expect("pinned");
                assert!(unwinds(|| world.lua.call(flaky, &[Value::Number(9.0)])));
                assert_eq!(
                    world.lua.call(flaky, &[Value::Number(9.0)]),
                    Ok(vec![Value::Number(10.0)])
                );

                // 2. Self-replacing host function: clears global & table ref, collects while still rooted on
                //    the call stack, installs a new host function, calls it, and then panics.
                let holder = world.lua.vm().new_table().expect("holder");
                world.lua.pin(Value::Table(holder)).expect("pin holder");
                let collect = world.lua.global("collectgarbage").expect("collectgarbage");
                world.lua.pin(collect).expect("pin collectgarbage");
                let sentinel = Arc::new(());
                let keep = sentinel.clone();
                let replacer: HostFunction = Arc::new(move |vm, _| {
                    let _ = &keep;
                    let globals = vm.globals();
                    vm.raw_set_field(globals, b"Mode", Value::Nil)?;
                    vm.raw_set_field(holder, b"cb", Value::Nil)?;
                    let mode = vm.new_string(b"collect")?;
                    vm.call(collect, &[mode])?;
                    let replacement: HostFunction = Arc::new(|vm, args| {
                        let n = vm.check_number(args, 0)?;
                        vm.results(&[Value::Number(n * 10.0 + 3.0)])
                    });
                    let next = vm.new_function("replacement", replacement)?;
                    vm.raw_set_field(globals, b"Mode", next)?;
                    vm.raw_set_field(holder, b"cb", next)?;
                    let check = vm.call(next, &[Value::Number(4.0)])?;
                    assert_eq!(check, vec![Value::Number(43.0)]);
                    panic!("panic after self-replacement");
                });
                let replacer = world.lua.function("replacer", replacer).expect("replacer");
                world.lua.set_global("Mode", replacer).expect("set Mode");
                world.lua.vm().raw_set_field(holder, b"cb", replacer).expect("set holder.cb");
                assert_eq!(Arc::strong_count(&sentinel), 2);
                assert!(unwinds(|| world.lua.call(replacer, &[])));
                // Ensure any residual stack reference is gone and verify the old closure is collected.
                world.lua.collect().expect("collect after panic");
                assert_eq!(Arc::strong_count(&sentinel), 1, "old replacer dropped ({stress:?})");
                let replacement = world.lua.global("Mode").expect("replacement Mode");
                assert_eq!(
                    world.lua.call(replacement, &[Value::Number(7.0)]),
                    Ok(vec![Value::Number(73.0)])
                );
            });
        }
    }

    /// A dynamically loaded unit whose call unwinds via a caught host panic must remain cleanly callable.
    #[cfg(feature = "open")]
    #[test]
    fn a_loaded_unit_recovers_after_a_caught_host_panic() {
        for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
            with(|world| {
                world.lua.set_gc_stress(stress);
                let src = b"
                    local function inner(flag, x)
                        if flag then Fail() end
                        return x + 5
                    end
                    return function(flag, x)
                        return inner(flag, x)
                    end
                ";
                let chunk = world.lua.load("panic_unit", src).expect("load");
                let func = world.lua.call(chunk, &[]).expect("init")[0];
                world.lua.pin(func).expect("pin");
                assert!(unwinds(|| world.lua.call(func, &[Value::Boolean(true), Value::Number(1.0)])));
                assert_eq!(
                    world.lua.call(func, &[Value::Boolean(false), Value::Number(37.0)]),
                    Ok(vec![Value::Number(42.0)])
                );
            });
        }
    }
}

/// Self-replacing host functions: clearing global and table bindings, running GC while the active
/// callee remains rooted on the call stack, installing and calling a replacement (directly and
/// recursively), and verifying the old closure is collected after return.
#[test]
fn a_host_function_that_replaces_itself_and_collects_mid_call_runs_cleanly() {
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        with(|world| {
            world.lua.set_gc_stress(stress);
            let holder = world.lua.vm().new_table().expect("holder");
            world.lua.pin(Value::Table(holder)).expect("pin holder");
            let collect = world.lua.global("collectgarbage").expect("collectgarbage");
            world.lua.pin(collect).expect("pin collectgarbage");

            // 1. Direct self-replacement + mid-call GC + immediate call to replacement.
            let sentinel = Arc::new(());
            let keep = sentinel.clone();
            let direct: HostFunction = Arc::new(move |vm, args| {
                let _ = &keep;
                let n = vm.check_number(args, 0)?;
                let globals = vm.globals();
                vm.raw_set_field(globals, b"Mode", Value::Nil)?;
                vm.raw_set_field(holder, b"cb", Value::Nil)?;
                let mode = vm.new_string(b"collect")?;
                vm.call(collect, &[mode])?;
                let replacement: HostFunction = Arc::new(|vm, args| {
                    let v = vm.check_number(args, 0)?;
                    vm.results(&[Value::Number(v + 100.0)])
                });
                let next = vm.new_function("replacement", replacement)?;
                vm.raw_set_field(globals, b"Mode", next)?;
                vm.raw_set_field(holder, b"cb", next)?;
                let inner = vm.call(next, &[Value::Number(n)])?;
                let Value::Number(inner_n) = inner[0] else {
                    panic!("number expected");
                };
                vm.results(&[Value::Number(inner_n + 1.0)])
            });
            let direct_val = world.lua.function("direct", direct).expect("direct");
            world.lua.set_global("Mode", direct_val).expect("set Mode");
            world.lua.vm().raw_set_field(holder, b"cb", direct_val).expect("set holder.cb");
            assert_eq!(Arc::strong_count(&sentinel), 2);
            assert_eq!(
                world.lua.call(direct_val, &[Value::Number(5.0)]),
                Ok(vec![Value::Number(106.0)])
            );
            world.lua.collect().expect("collect");
            assert_eq!(Arc::strong_count(&sentinel), 1, "direct old closure dropped ({stress:?})");
            let installed = world.lua.global("Mode").expect("Mode");
            assert_eq!(
                world.lua.call(installed, &[Value::Number(7.0)]),
                Ok(vec![Value::Number(107.0)])
            );

            // 2. Recursive self-replacement (depth 3 -> 2 -> 1 -> 0): at depth 0 drops all refs,
            //    collects, installs and calls replacement, then unwinds every recursive level.
            let rec_sentinel = Arc::new(());
            let rec_keep = rec_sentinel.clone();
            let rec: HostFunction = Arc::new(move |vm, args| {
                let _ = &rec_keep;
                let depth = vm.check_integer(args, 0)?;
                let globals = vm.globals();
                if depth > 0 {
                    let me = vm.raw_get_field(globals, b"Mode")?;
                    let sub = vm.call(me, &[Value::Number((depth - 1) as f64)])?;
                    let Value::Number(v) = sub[0] else {
                        panic!("number expected");
                    };
                    // On unwind, Mode must already point to the replacement!
                    let now = vm.raw_get_field(globals, b"Mode")?;
                    let probe = vm.call(now, &[Value::Number(depth as f64)])?;
                    let Value::Number(p) = probe[0] else {
                        panic!("number expected");
                    };
                    return vm.results(&[Value::Number(v + p)]);
                }
                vm.raw_set_field(globals, b"Mode", Value::Nil)?;
                vm.raw_set_field(holder, b"cb", Value::Nil)?;
                let mode = vm.new_string(b"collect")?;
                vm.call(collect, &[mode])?;
                let replacement: HostFunction = Arc::new(|vm, args| {
                    let v = vm.check_number(args, 0)?;
                    vm.results(&[Value::Number(v * 10.0)])
                });
                let next = vm.new_function("rec_replacement", replacement)?;
                vm.raw_set_field(globals, b"Mode", next)?;
                vm.raw_set_field(holder, b"cb", next)?;
                vm.call(next, &[Value::Number(2.0)]).and_then(|r| vm.results(&r))
            });
            let rec_val = world.lua.function("rec", rec).expect("rec");
            world.lua.set_global("Mode", rec_val).expect("set Mode");
            world.lua.vm().raw_set_field(holder, b"cb", rec_val).expect("set holder.cb");
            assert_eq!(Arc::strong_count(&rec_sentinel), 2);
            // depth 0 -> 20; depth 1 -> 20 + 10 = 30; depth 2 -> 30 + 20 = 50; depth 3 -> 50 + 30 = 80.
            assert_eq!(
                world.lua.call(rec_val, &[Value::Number(3.0)]),
                Ok(vec![Value::Number(80.0)])
            );
            world.lua.collect().expect("collect");
            assert_eq!(
                Arc::strong_count(&rec_sentinel),
                1,
                "recursive old closure dropped ({stress:?})"
            );
            let installed = world.lua.global("Mode").expect("Mode");
            assert_eq!(
                world.lua.call(installed, &[Value::Number(9.0)]),
                Ok(vec![Value::Number(90.0)])
            );
        });
    }
}

/// Self-replacing host functions invoked through Lua tail calls, errors (`pcall`), coroutines, and fuel exhaustion.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn a_self_replacing_host_function_handles_tail_calls_errors_coroutines_and_fuel() {
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        with(|world| {
            world.lua.set_gc_stress(stress);
            let collect = world.lua.global("collectgarbage").expect("collectgarbage");
            world.lua.pin(collect).expect("pin collectgarbage");
            let yield_fn = world
                .exec(("get_yield", "return coroutine.yield"), &[])
                .expect("yield")[0];
            world.lua.pin(yield_fn).expect("pin yield");

            // Helper: install a self-replacing host function in global `Mode` that optionally raises,
            // attempts a yield across the C boundary, or exhausts fuel after collecting itself.
            let install = |world: &mut World, action: &'static str| -> Arc<()> {
                let sentinel = Arc::new(());
                let keep = sentinel.clone();
                let func: HostFunction = Arc::new(move |vm, args| {
                    let _ = &keep;
                    let arg = vm.opt_integer(args, 0, 0)?;
                    let globals = vm.globals();
                    vm.raw_set_field(globals, b"Mode", Value::Nil)?;
                    // Drop any table slot passed as arg 2 (index 1) too.
                    if let Value::Table(tbl) = vm.arg(args, 1) {
                        vm.raw_set_field(tbl, b"fn", Value::Nil)?;
                    }
                    let mode = vm.new_string(b"collect")?;
                    vm.call(collect, &[mode])?;
                    let replacement: HostFunction = Arc::new(|vm, args| {
                        let x = vm.opt_integer(args, 0, 0)?;
                        vm.results(&[Value::Number((x + 50) as f64)])
                    });
                    let next = vm.new_function("after_replace", replacement)?;
                    vm.raw_set_field(globals, b"Mode", next)?;
                    match action {
                        "ok" => {
                            let res = vm.call(next, &[Value::Number(arg as f64)])?;
                            vm.results(&res)
                        }
                        "error" => Err(vm.error("replaced then errored")),
                        "yield" => {
                            let res = vm.call(yield_fn, &[Value::Number(arg as f64)]);
                            assert!(res.is_err(), "yield across host boundary must error");
                            let out = vm.call(next, &[Value::Number(arg as f64)])?;
                            vm.results(&out)
                        }
                        "fuel" => {
                            loop {
                                vm.charge_fuel(1 << 20)?;
                            }
                        }
                        _ => unreachable!(),
                    }
                });
                let func = world.lua.function("self_replacer", func).expect("func");
                world.lua.set_global("Mode", func).expect("set Mode");
                sentinel
            };

            // 1. Tail call invokes the self-replacing host function (still rooted on the call stack until return).
            let s1 = install(world, "ok");
            let out = world
                .exec(
                    (
                        "tail_replace",
                        "local t = { fn = Mode }
                         local function go() return t.fn(7, t) end
                         local a = go()
                         local b = Mode(8)
                         return a, b",
                    ),
                    &[],
                )
                .expect("tail_replace");
            assert_eq!(out, vec![Value::Number(57.0), Value::Number(58.0)]);
            world.lua.collect().expect("collect");
            assert_eq!(Arc::strong_count(&s1), 1, "tail-called replacer dropped ({stress:?})");

            // 2. Error raised after self-replacement + mid-call GC, caught by pcall.
            let s2 = install(world, "error");
            let out = world
                .exec(
                    (
                        "err_replace",
                        "local t = { fn = Mode }
                         local function go() return t.fn(3, t) end
                         local ok, msg = pcall(go)
                         return ok, msg, Mode(4)",
                    ),
                    &[],
                )
                .expect("err_replace");
            assert_eq!(out[0], Value::Boolean(false));
            assert!(world.text(out[1]).contains("replaced then errored"));
            assert_eq!(out[2], Value::Number(54.0));
            world.lua.collect().expect("collect");
            assert_eq!(Arc::strong_count(&s2), 1, "erroring replacer dropped ({stress:?})");

            // 3. Coroutine yield before & after self-replacement + attempted yield inside host fn.
            let s3 = install(world, "yield");
            let out = world
                .exec(
                    (
                        "coro_replace",
                        "local t = { fn = Mode }
                         local co = coroutine.create(function()
                             coroutine.yield('before')
                             local r = t.fn(9, t)
                             coroutine.yield(r)
                             return Mode(10)
                         end)
                         local ok1, v1 = coroutine.resume(co)
                         local ok2, v2 = coroutine.resume(co)
                         local ok3, v3 = coroutine.resume(co)
                         return ok1, v1, ok2, v2, ok3, v3",
                    ),
                    &[],
                )
                .expect("coro_replace");
            assert_eq!(out[0], Value::Boolean(true));
            assert_eq!(world.text(out[1]), "before");
            assert_eq!(out[2], Value::Boolean(true));
            assert_eq!(out[3], Value::Number(59.0));
            assert_eq!(out[4], Value::Boolean(true));
            assert_eq!(out[5], Value::Number(60.0));
            world.lua.collect().expect("collect");
            assert_eq!(Arc::strong_count(&s3), 1, "coroutine replacer dropped ({stress:?})");

            // 4. Fuel exhaustion mid-call after self-replacement + mid-call GC.
            #[cfg(feature = "counts")]
            {
                let s4 = install(world, "fuel");
                let err = world.exec(
                    (
                        "fuel_replace",
                        "local t = { fn = Mode }
                         local function go() return t.fn(1, t) end
                         return go()",
                    ),
                    &[],
                );
                assert_eq!(err, Err(Error::Limit(Limit::FuelPerCall)));
                world.lua.collect().expect("collect");
                assert_eq!(Arc::strong_count(&s4), 1, "fuel-exhausted replacer dropped ({stress:?})");
                let next = world.lua.global("Mode").expect("replacement Mode");
                assert_eq!(
                    world.lua.call(next, &[Value::Number(12.0)]),
                    Ok(vec![Value::Number(62.0)])
                );
            }
        });
    }
}

/// A dynamically loaded unit whose last Lua reference is dropped and collected mid-execution
/// (direct, deeply recursive, tail-called into GC + slot reuse, `__tostring` tail call,
/// coroutine yield/resume while dead-referenced, error unwinding, and fuel exhaustion).
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn a_loaded_unit_whose_last_reference_is_collected_mid_call_finishes_cleanly() {
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        with(|world| {
            world.lua.set_gc_stress(stress);
            let out = world
                .exec(
                    (
                        "dead_unit_lifetime",
                        r#"
                        -- 1. Direct self-drop + GC mid-call inside a multi-function loaded chunk.
                        local direct_holder = {}
                        direct_holder.fn = assert(loadstring([[
                            local holder = ...
                            local function inner(n)
                                if n == 0 then
                                    holder.fn = nil
                                    collectgarbage('collect')
                                    return 1
                                end
                                return inner(n - 1) + 1
                            end
                            return inner(40)
                        ]]))
                        local r1 = direct_holder.fn(direct_holder)

                        -- 2. Tail call into another loaded function replaces the frame (`replace_with`),
                        --    allowing GC to sweep the dead unit and a new loadstring to run cleanly.
                        local slot_replacement
                        local function sweep_and_reuse(tag)
                            collectgarbage('collect')
                            collectgarbage('collect')
                            slot_replacement = assert(loadstring("return function(x) return x * 3 + 7 end"))()
                            return tag .. ':' .. tostring(slot_replacement(10))
                        end
                        _G.sweep_and_reuse = sweep_and_reuse
                        local tail_box = {}
                        tail_box.f = assert(loadstring([[
                            local function finish(box)
                                box.f = nil
                                return sweep_and_reuse('tail')
                            end
                            return function(box)
                                return finish(box)
                            end
                        ]]))()
                        local r2 = tail_box.f(tail_box)
                        local r2_after = slot_replacement(20)

                        -- 3. __tostring metamethod tail call dropping the last reference to the loaded unit.
                        local ts_replacement
                        local ts_box = {}
                        local ts_obj = setmetatable({}, {
                            __tostring = function()
                                ts_box.f = nil
                                collectgarbage('collect')
                                collectgarbage('collect')
                                ts_replacement = assert(loadstring("return 'ts_new'"))
                                return 'ts_val:' .. ts_replacement()
                            end
                        })
                        ts_box.f = assert(loadstring([[
                            local obj = ...
                            return tostring(obj)
                        ]]))
                        local r3 = ts_box.f(ts_obj)
                        local r3_after = ts_replacement()

                        -- 4. Coroutine tail-calls into yield while the unit's last reference is dropped;
                        --    caller sweeps the unit and loads a replacement before resuming the coroutine.
                        local function yield_then_tag(v)
                            coroutine.yield('paused:' .. v)
                            return 'resumed:' .. v
                        end
                        _G.yield_then_tag = yield_then_tag
                        local co_box = {}
                        co_box.f = assert(loadstring([[
                            local box = ...
                            box.f = nil
                            return yield_then_tag('dead_unit')
                        ]]))
                        local co = coroutine.create(function()
                            return co_box.f(co_box)
                        end)
                        local ok1, y1 = coroutine.resume(co)
                        collectgarbage('collect')
                        collectgarbage('collect')
                        local co_replacement = assert(loadstring("return 777"))
                        local ok2, y2 = coroutine.resume(co)
                        local r4_after = co_replacement()

                        -- 5. Coroutine yields directly inside a loaded unit and is then abandoned (dropped).
                        local abandoned = coroutine.create(assert(loadstring([[
                            coroutine.yield('abandon_me')
                            return 'never'
                        ]])))
                        local ok_ab, ab_v = coroutine.resume(abandoned)
                        abandoned = nil
                        collectgarbage('collect')

                        -- 6. Error unwinding after tail-calling out of a dead-referenced loaded unit.
                        local err_replacement
                        local function sweep_and_fail()
                            collectgarbage('collect')
                            collectgarbage('collect')
                            err_replacement = assert(loadstring("return 888"))
                            error('boom_after_sweep')
                        end
                        _G.sweep_and_fail = sweep_and_fail
                        local err_box = {}
                        err_box.f = assert(loadstring([[
                            local box = ...
                            box.f = nil
                            return sweep_and_fail()
                        ]]))
                        local ok_err, err_msg = pcall(err_box.f, err_box)
                        local r6_after = err_replacement()

                        return r1, r2, r2_after, r3, r3_after, ok1, y1, ok2, y2, r4_after, ok_ab, ab_v, ok_err, err_msg, r6_after
                        "#,
                    ),
                    &[],
                )
                .expect("dead_unit_lifetime");
            assert_eq!(out[0], Value::Number(41.0), "direct recursive ({stress:?})");
            assert_eq!(world.text(out[1]), "tail:37");
            assert_eq!(out[2], Value::Number(67.0));
            assert_eq!(world.text(out[3]), "ts_val:ts_new");
            assert_eq!(world.text(out[4]), "ts_new");
            assert_eq!(out[5], Value::Boolean(true));
            assert_eq!(world.text(out[6]), "paused:dead_unit");
            assert_eq!(out[7], Value::Boolean(true));
            assert_eq!(world.text(out[8]), "resumed:dead_unit");
            assert_eq!(out[9], Value::Number(777.0));
            assert_eq!(out[10], Value::Boolean(true));
            assert_eq!(world.text(out[11]), "abandon_me");
            assert_eq!(out[12], Value::Boolean(false));
            assert!(world.text(out[13]).contains("boom_after_sweep"));
            assert_eq!(out[14], Value::Number(888.0));

            // 7. Fuel exhaustion after tail-calling out of a dead-referenced loaded unit.
            #[cfg(feature = "counts")]
            {
                let res = world.exec(
                    (
                        "dead_unit_fuel",
                        r#"
                        local function sweep_and_burn()
                            collectgarbage('collect')
                            collectgarbage('collect')
                            _G.fuel_repl = assert(loadstring("return 999"))
                            Charge(1000000000)
                        end
                        _G.sweep_and_burn = sweep_and_burn
                        local box = {}
                        box.f = assert(loadstring([[
                            local b = ...
                            b.f = nil
                            return sweep_and_burn()
                        ]]))
                        return box.f(box)
                        "#,
                    ),
                    &[],
                );
                assert_eq!(res, Err(Error::Limit(Limit::FuelPerCall)));
                let repl = world.lua.global("fuel_repl").expect("fuel_repl");
                assert_eq!(world.lua.call(repl, &[]), Ok(vec![Value::Number(999.0)]));
            }
        });
    }
}

/// Direct `return pcall(sweep)` holds the lent unit handle across `clear_frame` while GC sweeps the dead
/// unit and a fresh `loadstring` reuses its userdata slot. Returning the stale handle must not pollute the
/// replacement unit's spares (`Shared::ptr_eq` ABA guard).
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn a_stale_unit_handle_after_tail_pcall_sweep_does_not_corrupt_reused_slot() {
    with(|world| {
        world.lua.set_gc_stress(GcStress::Off);
        let out = world
            .exec(
                (
                    "aba_tail_pcall_direct",
                    r#"
                    local new
                    function sweep()
                        collectgarbage()
                        collectgarbage()
                        new = assert(loadstring('return 222'))
                        return 111
                    end
                    local box = {}
                    box.f = assert(loadstring('local b = ... b.f = nil return pcall(sweep)'))
                    local ok, a = box.f(box)
                    return ok, a, new(), new()
                    "#,
                ),
                &[],
            )
            .expect("aba_tail_pcall_direct");
        assert_eq!(
            out,
            vec![
                Value::Boolean(true),
                Value::Number(111.0),
                Value::Number(222.0),
                Value::Number(222.0),
            ]
        );
    });
}

/// A coroutine suspended inside a `return pcall(...)` tail call holds the lent unit handle across
/// `clear_frame`; sweeping and loading a replacement before resuming must not let the resumed return
/// push the stale unit into the replacement's spares.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn a_stale_unit_handle_across_yield_sweep_does_not_corrupt_reused_slot() {
    with(|world| {
        world.lua.set_gc_stress(GcStress::Off);
        let out = world
            .exec(
                (
                    "aba_tail_pcall_yield",
                    r#"
                    function yielder()
                        coroutine.yield('paused')
                        return 111
                    end
                    local co = coroutine.create(function()
                        local box = {}
                        box.f = assert(loadstring('local b = ... b.f = nil return pcall(yielder)'))
                        return box.f(box)
                    end)
                    local ok1, y1 = coroutine.resume(co)
                    collectgarbage()
                    collectgarbage()
                    local new = assert(loadstring('return 222'))
                    local ok2, pok, a = coroutine.resume(co)
                    return ok1, y1, ok2, pok, a, new(), new()
                    "#,
                ),
                &[],
            )
            .expect("aba_tail_pcall_yield");
        assert_eq!(out[0], Value::Boolean(true));
        assert_eq!(world.text(out[1]), "paused");
        assert_eq!(out[2], Value::Boolean(true));
        assert_eq!(out[3], Value::Boolean(true));
        assert_eq!(out[4], Value::Number(111.0));
        assert_eq!(out[5], Value::Number(222.0));
        assert_eq!(out[6], Value::Number(222.0));
    });
}

/// When the callee of `return pcall(...)` sweeps the dead unit, reuses its userdata slot, and raises an
/// error, returning the stale unit handle must not corrupt the replacement unit's spares.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn a_stale_unit_handle_after_tail_pcall_error_sweep_does_not_corrupt_reused_slot() {
    with(|world| {
        world.lua.set_gc_stress(GcStress::Off);
        let out = world
            .exec(
                (
                    "aba_tail_pcall_error",
                    r#"
                    local new
                    function sweep_and_err()
                        collectgarbage()
                        collectgarbage()
                        new = assert(loadstring('return 222'))
                        error('boom_aba')
                    end
                    local box = {}
                    box.f = assert(loadstring('local b = ... b.f = nil return pcall(sweep_and_err)'))
                    local ok, msg = box.f(box)
                    return ok, msg, new(), new()
                    "#,
                ),
                &[],
            )
            .expect("aba_tail_pcall_error");
        assert_eq!(out[0], Value::Boolean(false));
        assert!(world.text(out[1]).contains("boom_aba"));
        assert_eq!(out[2], Value::Number(222.0));
        assert_eq!(out[3], Value::Number(222.0));
    });
}

/// When a resumable builtin tail-called from a loaded unit (`string.gsub`) sweeps the dead unit, reuses its
/// userdata slot, and raises an uncaught error unwinding through `Activation::finish_all`, returning the
/// stale unit handle on the error path must not corrupt the replacement unit's spares.
#[cfg(any(feature = "interpreter", feature = "open"))]
#[test]
fn a_stale_unit_handle_after_error_unwind_sweep_does_not_corrupt_reused_slot() {
    with(|world| {
        world.lua.set_gc_stress(GcStress::Off);
        let out = world
            .exec(
                (
                    "aba_tail_error_unwind",
                    r#"
                    local new
                    function sweep_and_err()
                        collectgarbage()
                        collectgarbage()
                        new = assert(loadstring('return 222'))
                        error('boom_unwind')
                    end
                    local box = {}
                    box.f = assert(loadstring("local b = ... b.f = nil return string.gsub('x', 'x', sweep_and_err)"))
                    local ok, msg = pcall(box.f, box)
                    return ok, msg, new(), new()
                    "#,
                ),
                &[],
            )
            .expect("aba_tail_error_unwind");
        assert_eq!(out[0], Value::Boolean(false));
        assert!(world.text(out[1]).contains("boom_unwind"));
        assert_eq!(out[2], Value::Number(222.0));
        assert_eq!(out[3], Value::Number(222.0));
    });
}
