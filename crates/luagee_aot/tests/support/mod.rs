//! Compiles Lua programs into one executable and runs them; the interpreter runs the same ones, for comparison.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use luagee_aot::compile::emit::Options;
use luagee_aot::compile::project::Build;
use luagee_aot::compile::{Folders, Source, compile};

#[allow(
    dead_code,
    clippy::duplicate_mod,
    reason = "shared across integration test targets"
)]
#[path = "../../../luagee/tests/support/gc.rs"]
mod gc;

pub use gc::source_observes_gc;

/// A hang guard only: no program comes near it.
const DEADLINE: Duration = Duration::from_secs(300);
/// The Rust stack the compiler and the interpreter run on.
const STACK: usize = 64 << 20;

/// What a program may be run under: nothing it prints depends on it.
pub const PLAIN: &[(&str, &str)] = &[];
pub const SEEDS: [&[(&str, &str)]; 2] = [
    &[("LUAGEE_AOT_SEED", "1")],
    &[("LUAGEE_AOT_SEED", "18446744073709551557")],
];
/// Distinct SipHash keys for checking interpreter hash-seed independence.
pub const INTERP_SEEDS: [[u64; 2]; 2] = [[0, 0], [0x1234_5678_9abc_def0, 0xfedc_ba98_7654_3210]];
/// Everything dead is collected at every chance.
pub const STRESS: &[(&str, &str)] = &[("LUAGEE_AOT_STRESS", "1")];
/// Runtime environment knobs read by compiled AOT binaries; cleared before applying per-run settings so ambient
/// shell variables cannot silently alter test or measurement results.
pub const SCRUBBED_AOT_ENV: &[&str] = &[
    "LUAGEE_AOT_LEAVE",
    "LUAGEE_AOT_STRESS",
    "LUAGEE_AOT_SEED",
    "LUAGEE_AOT_MEMORY",
    "LUAGEE_AOT_MATH",
    "LUAGEE_AOT_FUEL",
    "LUAGEE_AOT_EXPLAIN",
    "LUAGEE_BENCH_STATS",
];

#[derive(Clone, Debug)]
pub struct Program {
    /// What it goes by.
    pub name: String,
    /// Where its modules are.
    pub folder: PathBuf,
    /// The name of its main chunk, and its text.
    pub chunk: String,
    pub text: Vec<u8>,
}

/// How a program ended: what it printed, and the first line of the error that ended it.
#[derive(Clone, PartialEq, Eq)]
pub struct Ended {
    pub printed: Vec<u8>,
    pub error: Option<String>,
}

impl Program {
    pub fn read(path: &Path) -> Program {
        Program {
            name: path
                .file_stem()
                .expect("a file")
                .to_string_lossy()
                .into_owned(),
            folder: path.parent().expect("a folder").to_owned(),
            chunk: path
                .file_name()
                .expect("a file")
                .to_string_lossy()
                .into_owned(),
            text: std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())),
        }
    }

    /// Every Lua program of a folder, by name.
    pub fn all(folder: &Path) -> Vec<Program> {
        let entries =
            std::fs::read_dir(folder).unwrap_or_else(|e| panic!("{}: {e}", folder.display()));
        let mut paths: Vec<PathBuf> = entries
            .map(|entry| entry.expect("an entry").path())
            .collect();
        paths.retain(|path| path.extension().is_some_and(|extension| extension == "lua"));
        paths.sort();
        paths.iter().map(|path| Program::read(path)).collect()
    }

    /// The Rust the compiler makes of it and whether it needs open mode, or its errors.
    pub fn translate_compiled(&self, options: &Options) -> Result<(String, bool), String> {
        let options = &Options {
            open: options.open || !options.closed && opens_all(),
            ..options.clone()
        };
        let main = Source {
            name: format!("@{}", self.chunk).into_bytes(),
            text: self.text.clone(),
        };
        let compiled = compile(&main, &mut Folders(vec![self.folder.clone()]), options);
        let compiled = compiled.map(|compiled| (compiled.text, compiled.open));
        compiled.map_err(|errors| errors.iter().map(|error| format!("{error}\n")).collect())
    }

    /// The Rust the compiler makes of it, or its errors.
    pub fn translate(&self, options: &Options) -> Result<String, String> {
        self.translate_compiled(options).map(|(text, _)| text)
    }

    /// Whether it loads code nobody knows before it runs. With LUAGEE_AOT_OPEN=1 all do.
    pub fn loads_more(&self) -> bool {
        let closed = Options {
            closed: true,
            ..Options::default()
        };
        opens_all() || self.translate(&closed).is_err()
    }

    /// Runs it on the interpreter.
    pub fn interpret(&self) -> Ended {
        self.interpret_counting().0
    }

    /// Runs it on the interpreter; the fuel it spent is returned too.
    pub fn interpret_counting(&self) -> (Ended, u64) {
        self.interpret_within(luagee::Limits::DEFAULT)
    }

    /// Runs it on the interpreter with an explicit SipHash key; the fuel it spent is returned too.
    pub fn interpret_counting_with_hash(&self, hash: [u64; 2]) -> (Ended, u64) {
        self.interpret_counting_with_stress(hash, luagee::GcStress::Off)
    }

    /// Runs it on the interpreter with an explicit SipHash key and GC stress mode; the fuel it spent is returned too.
    pub fn interpret_counting_with_stress(
        &self,
        hash: [u64; 2],
        stress: luagee::GcStress,
    ) -> (Ended, u64) {
        self.interpret_with_keys_and_stress(
            luagee::Limits::DEFAULT,
            luagee::Keys { hash, random: 0 },
            stress,
        )
    }

    /// The same under some limits, but for the fuel's.
    pub fn interpret_within(&self, limits: luagee::Limits) -> (Ended, u64) {
        self.interpret_with_keys(
            limits,
            luagee::Keys {
                hash: [0; 2],
                random: 0,
            },
        )
    }

    /// Runs it on the interpreter under explicit limits and hash/random keys.
    pub fn interpret_with_keys(&self, limits: luagee::Limits, keys: luagee::Keys) -> (Ended, u64) {
        self.interpret_with_keys_and_stress(limits, keys, luagee::GcStress::Off)
    }

    /// Runs it on the interpreter under explicit limits, hash/random keys, and GC stress mode.
    pub fn interpret_with_keys_and_stress(
        &self,
        limits: luagee::Limits,
        keys: luagee::Keys,
        stress: luagee::GcStress,
    ) -> (Ended, u64) {
        self.interpret_with_budget_keys_and_stress(limits, keys, stress, 1 << 40)
    }

    /// Runs it on the interpreter with an exact fuel budget `budget` and default SipHash key.
    pub fn interpret_with_fuel_budget(&self, budget: u64) -> (Ended, u64) {
        self.interpret_with_budget_keys_and_stress(
            luagee::Limits::DEFAULT,
            luagee::Keys {
                hash: INTERP_SEEDS[0],
                random: 0,
            },
            luagee::GcStress::Off,
            budget,
        )
    }

    /// Runs it on the interpreter under explicit limits, hash/random keys, GC stress mode, and exact fuel budget.
    pub fn interpret_with_budget_keys_and_stress(
        &self,
        limits: luagee::Limits,
        keys: luagee::Keys,
        stress: luagee::GcStress,
        budget: u64,
    ) -> (Ended, u64) {
        let limits = limits.with_fuel_per_call(budget).with_fuel_per_tick(budget);
        let mut lua = luagee::Lua::new(limits, keys).expect("an interpreter");
        if stress != luagee::GcStress::Off {
            lua.set_gc_stress(stress);
        }
        let printed = Arc::new(Mutex::new(Vec::new()));
        let sink = printed.clone();
        lua.set_print(Box::new(move |text| {
            sink.lock().expect("the sink").extend_from_slice(text)
        }));
        lua.set_loader(
            luagee::FolderLoader::new(&self.folder, limits.module_size as u64)
                .expect("the program's folder"),
        );
        let ended = lua.exec(&self.chunk, &self.text);
        let error = ended.err().map(|error| first_line(&error.to_string()));
        let spent = budget - lua.tick_fuel_left();
        drop(lua);
        let printed = Arc::into_inner(printed)
            .expect("the interpreter is gone")
            .into_inner()
            .expect("the sink");
        (Ended { printed, error }, spent)
    }

    /// What is recorded beside it, for a program that ends without an error.
    pub fn recorded(&self) -> Ended {
        let path = self.folder.join(&self.chunk).with_extension("out");
        Ended {
            printed: std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())),
            error: None,
        }
    }
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().to_owned()
}

/// LUAGEE_AOT_OPEN=1 compiles every program as one that loads code nobody knows, unless a test says that it must not:
/// they must do the same.
pub fn opens_all() -> bool {
    std::env::var_os("LUAGEE_AOT_OPEN").is_some()
}

/// Executables that hold several programs each, or one that loads each as it starts.
pub struct Batch {
    built: Vec<PathBuf>,
    /// The programs of each. One that is alone needs not be named.
    names: Vec<Vec<String>>,
    loads: bool,
    /// Compiled code is left at every so many of the places where that is possible, in each run.
    left: Option<&'static str>,
}

/// How much Rust goes into one executable when all programs may load more: rustc takes many times the memory for the
/// forms of their functions that may be suspended.
const OPEN_TEXT: usize = 4 << 20;

/// Splits programs so that no part has much more text than that.
fn parts(texts: Vec<(String, String, bool)>) -> Vec<Vec<(String, String, bool)>> {
    let most = if opens_all() { OPEN_TEXT } else { usize::MAX };
    let (mut parts, mut size) = (vec![Vec::new()], 0);
    for text in texts {
        if size > most {
            parts.push(Vec::new());
            size = 0;
        }
        size += text.1.len();
        parts.last_mut().expect("the first is there").push(text);
    }
    parts
}

/// Runs the source that its arguments make up, after the chunk's name: bytes no argument may have are written in
/// hexadecimal.
const LAUNCHER: &str = r#"
local pieces, i = { select(2, ...) }, 0
local function byte(digits) return string.char(tonumber(digits, 16)) end
local function read() i = i + 1 return pieces[i] and (pieces[i]:gsub("\1(%x%x)", byte)) end
return assert(load(read, (...)))()
"#;

/// The arguments the launcher takes for a program.
fn launched(program: &Program) -> Vec<String> {
    // The longest that every system takes is some four times as long.
    let pieces = program.text.chunks(10_000).map(|piece| {
        let bytes = piece.iter().map(|&byte| match byte {
            2..=0x7f => char::from(byte).to_string(),
            _ => format!("\u{1}{byte:02x}"),
        });
        bytes.collect()
    });
    [format!("@{}", program.chunk)]
        .into_iter()
        .chain(pieces)
        .collect()
}

/// What is run of an executable for another system: `wasmtime compile` makes of it what `wasmtime run` need not compile
/// again for each program.
fn prepared(built: PathBuf) -> PathBuf {
    let Ok(compiler) = std::env::var("LUAGEE_AOT_COMPILER") else {
        return built;
    };
    let made = built.with_extension("compiled");
    let mut words = compiler.split_whitespace();
    let compiled = Command::new(words.next().expect("a compiler"))
        .args(words)
        .arg("-o")
        .args([&made, &built])
        .status();
    assert!(compiled.expect("the compiler").success(), "{compiler}");
    made
}

impl Batch {
    /// An executable that knows nothing of the programs it is given.
    pub fn launcher(fuel: bool) -> Batch {
        static BUILT: [OnceLock<Vec<PathBuf>>; 2] = [const { OnceLock::new() }; 2];
        let built = BUILT[usize::from(fuel)].get_or_init(|| {
            let options = Options {
                fuel,
                ..Options::default()
            };
            let name = if fuel { "launcher_fuel" } else { "launcher" };
            Batch::launcher_with(name, &options).built
        });
        Batch {
            built: built.clone(),
            names: Vec::new(),
            loads: true,
            left: None,
        }
    }

    /// The same with other options.
    pub fn launcher_with(name: &str, options: &Options) -> Batch {
        let launcher = Program {
            name: "launcher".to_owned(),
            folder: PathBuf::new(),
            chunk: "launcher.lua".to_owned(),
            text: LAUNCHER.into(),
        };
        Batch {
            loads: true,
            left: None,
            ..Batch::build(name, &[launcher], options)
        }
    }

    /// Compiles programs; `name` keeps apart what tests that run side by side build.
    pub fn build(name: &str, programs: &[Program], options: &Options) -> Batch {
        Batch::build_at(name, programs, options, 1)
    }

    /// Compiles programs in open selective mode, compiling only odd-lined (`odd = true`) or
    /// even-lined (`odd = false`) functions via `Options::hot` and leaving the rest to the evaluator.
    pub fn build_half(name: &str, programs: &[Program], options: &Options, odd: bool) -> Batch {
        Batch::build_with(
            name,
            programs,
            options.fuel,
            |program| {
                let hot = hot_half(program, options, odd);
                Options {
                    open: true,
                    closed: false,
                    hot: Some(hot),
                    ..options.clone()
                }
            },
            1,
        )
    }

    /// Compiles programs at an explicit rustc optimization level (`0..=3`).
    pub fn build_at(name: &str, programs: &[Program], options: &Options, level: u8) -> Batch {
        Batch::build_with(name, programs, options.fuel, |_| options.clone(), level)
    }

    /// Compiles programs using per-program options derived by `options_for`.
    pub fn build_with(
        name: &str,
        programs: &[Program],
        fuel: bool,
        options_for: impl Fn(&Program) -> Options + Sync,
        level: u8,
    ) -> Batch {
        let translated = each(programs, |program| {
            let opts = options_for(program);
            (program.name.clone(), program.translate_compiled(&opts))
        });
        let refused: Vec<String> = translated
            .iter()
            .filter_map(|(name, text)| Some(format!("{name}: {}", text.as_ref().err()?)))
            .collect();
        assert!(
            refused.is_empty(),
            "{} programs do not compile:\n{}",
            refused.len(),
            refused.join("")
        );
        let texts: Vec<(String, String, bool)> = translated
            .into_iter()
            .filter_map(|(name, compiled)| {
                let (text, open) = compiled.ok()?;
                Some((name, text, open))
            })
            .collect();
        // What all programs need of the runtime is the same per `(fuel, open, level)` tuple, and built once for all
        // tests. Cargo builds one project at a time in a target folder, so tests that run side by side may have a
        // folder for each group of them.
        let group = std::env::var("LUAGEE_AOT_GROUP").unwrap_or_default();
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("aot")
            .join(group);
        let parts = parts(texts);
        let mut batch = Batch {
            built: Vec::new(),
            names: Vec::new(),
            loads: false,
            left: None,
        };
        for (i, part) in parts.iter().enumerate() {
            let open = part.iter().any(|(_, _, open)| *open);
            let base = match (fuel, open) {
                (false, false) => "target",
                (true, false) => "target_fuel",
                (false, true) => "target_open",
                (true, true) => "target_fuel_open",
            };
            let shared = match level {
                1 => base.to_owned(),
                _ => format!("{base}_o{level}"),
            };
            let texts: Vec<(String, String)> = part
                .iter()
                .map(|(name, text, _)| (name.clone(), text.clone()))
                .collect();
            let name = match i {
                0 => name.to_owned(),
                _ => format!("{name}_{i}"),
            };
            let build = Build {
                target: folder.join(shared),
                folder: folder.join(&name),
                name: format!("test-{name}"),
                level,
                whole: false,
                processor: "native".to_owned(),
                system: std::env::var("LUAGEE_AOT_TARGET").ok(),
                fuel,
                open,
            };
            build.write(&texts).expect("the project's files");
            let built = build
                .run()
                .unwrap_or_else(|e| panic!("the generated code does not build:\n{e}"));
            batch.built.push(prepared(built));
            let names = texts.iter().map(|(name, _)| name.clone());
            batch.names.push(names.collect());
        }
        batch
    }

    /// Which executable a program is in.
    fn part(&self, program: &Program) -> usize {
        let part = self
            .names
            .iter()
            .position(|names| names.contains(&program.name));
        part.unwrap_or(0)
    }

    /// The executable's own bytes.
    pub fn bytes(&self) -> Vec<u8> {
        std::fs::read(&self.built[0]).expect("the executable")
    }

    pub fn run(&self, program: &Program, variables: &[(&str, &str)]) -> Ended {
        self.run_saying(program, variables).0
    }

    /// Runs a program; the fuel it spent is returned too.
    pub fn run_counting(&self, program: &Program, variables: &[(&str, &str)]) -> (Ended, u64) {
        let (ended, said) = self.run_saying(
            program,
            &[variables, &[("LUAGEE_BENCH_STATS", "1")]].concat(),
        );
        let spent = said
            .lines()
            .find_map(|line| line.strip_prefix("fuel=")?.parse().ok());
        (
            ended,
            spent.unwrap_or_else(|| panic!("{} did not say what it spent: {said}", program.name)),
        )
    }

    /// Runs a program that may map so many bytes of memory besides its stack, where the system can hold it to that. Its
    /// error is there with all its lines.
    pub fn run_within(&self, room: usize, program: &Program, variables: &[(&str, &str)]) -> Ended {
        let elsewhere = std::env::var_os("LUAGEE_AOT_RUNNER").is_some();
        let (ended, said) = if cfg!(not(target_os = "linux")) || elsewhere {
            self.run_saying(program, variables)
        } else {
            let mapped =
                (luagee_aot::rt::compact_stack_size(&luagee::Limits::DEFAULT) + room) >> 10;
            let mut command = Command::new("sh");
            let limited = format!("ulimit -v {mapped} && exec \"$0\" \"$@\"");
            command.args(["-c", &limited]);
            command.arg(&self.built[self.part(program)]);
            // Else glibc reserves 128 MiB for each thread, of which hardly anything is used.
            command.env("MALLOC_ARENA_MAX", "1");
            self.finish(command, program, &self.settings(variables))
        };
        Ended {
            error: ended.error.map(|_| said.trim_end().to_owned()),
            ..ended
        }
    }

    /// Programs whose functions go on in the evaluator wherever they can be left: what holds for compiled code must hold
    /// for a call that is half that and half evaluated.
    pub fn build_left(name: &str, programs: &[Program], options: &Options) -> Batch {
        let options = Options {
            open: true,
            exits_everywhere: true,
            ..options.clone()
        };
        Batch {
            left: Some("1"),
            ..Batch::build(name, programs, &options)
        }
    }

    fn settings<'a>(&self, variables: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
        let left = self.left.map(|every| ("LUAGEE_AOT_LEAVE", every));
        [variables, left.as_slice()].concat()
    }

    /// Runs a program; what it wrote to its error output is returned too.
    pub fn run_saying(&self, program: &Program, variables: &[(&str, &str)]) -> (Ended, String) {
        let variables = &self.settings(variables);
        // Elsewhere than on this system another program runs it, and is told the variables: `wasmtime run`.
        let command = match std::env::var("LUAGEE_AOT_RUNNER") {
            Err(_) => Command::new(&self.built[self.part(program)]),
            Ok(runner) => {
                let mut words = runner.split_whitespace();
                let mut command = Command::new(words.next().expect("a runner"));
                command.args(words);
                command.args(
                    variables
                        .iter()
                        .map(|(name, value)| format!("--env={name}={value}")),
                );
                if program.folder.is_dir() {
                    command.arg(format!("--dir={}::/files", program.folder.display()));
                    command.arg("--env=LUAGEE_AOT_PATH=/files");
                }
                command.arg(&self.built[self.part(program)]);
                command
            }
        };
        self.finish(command, program, variables)
    }

    /// Runs a command that starts the executable, for one program.
    fn finish(
        &self,
        mut command: Command,
        program: &Program,
        variables: &[(&str, &str)],
    ) -> (Ended, String) {
        let args = match self.names.get(self.part(program)) {
            _ if self.loads => launched(program),
            Some(names) if names.len() > 1 => vec![program.name.clone()],
            _ => Vec::new(),
        };
        for var in SCRUBBED_AOT_ENV {
            command.env_remove(var);
        }
        command
            .args(args)
            .env("LUAGEE_AOT_PATH", &program.folder)
            .envs(variables.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command.spawn().expect("the executable");
        let (done, output) = mpsc::channel();
        std::thread::spawn(move || done.send(child.wait_with_output()));
        let output = output
            .recv_timeout(DEADLINE)
            .unwrap_or_else(|_| panic!("{} did not end within the hang guard", program.name));
        let output = output.expect("its output");
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        let ended = Ended {
            printed: output.stdout,
            error: (!output.status.success()).then(|| first_line(&said)),
        };
        (ended, said)
    }

    /// Runs every program under each of some settings, and fails telling each one that did not end as expected.
    pub fn check(
        &self,
        programs: &[Program],
        expect: impl Fn(&Program) -> Ended + Sync,
        settings: &[&[(&str, &str)]],
    ) {
        let differences = each(programs, |program| {
            let expected = expect(program);
            let differs = |setting: &&[(&str, &str)]| {
                let what = expected.difference(&self.run(program, setting))?;
                Some(format!("{} {setting:?}: {what}", program.name))
            };
            settings.iter().filter_map(differs).collect::<Vec<_>>()
        });
        let differences = differences.concat();
        assert!(
            differences.is_empty(),
            "{} ended otherwise:\n{}",
            differences.len(),
            differences.join("\n")
        );
    }
}

impl Ended {
    /// Where another end first differs from this one.
    pub fn difference(&self, other: &Ended) -> Option<String> {
        if self == other {
            return None;
        }
        let (mut wanted, mut got) = (
            self.printed.split(|b| *b == b'\n'),
            other.printed.split(|b| *b == b'\n'),
        );
        for line in 1.. {
            let (want, get) = (wanted.next(), got.next());
            if want.is_none() && get.is_none() {
                break;
            }
            if want != get {
                let shown = |text: Option<&[u8]>| {
                    text.map_or("the end".to_owned(), |text| {
                        format!("{:?}", String::from_utf8_lossy(text))
                    })
                };
                return Some(format!(
                    "line {line}: expected {}, got {} (error {:?})",
                    shown(want),
                    shown(get),
                    other.error
                ));
            }
        }
        Some(format!(
            "expected the error {:?}, got {:?}",
            self.error, other.error
        ))
    }
}

/// Collects `(source, line)` pairs for every function in `program` (including its statically
/// reachable modules and chunks) whose definition line matches `odd` (`line % 2 == 1` vs `0`).
pub fn hot_half(program: &Program, options: &Options, odd: bool) -> BTreeSet<(String, u32)> {
    let mut hir = luagee_aot::compile::hir::Hir::default();
    let chunk_name = format!("@{}", program.chunk);
    let main = hir
        .add_chunk(&program.text, chunk_name.as_bytes())
        .unwrap_or_else(|e| panic!("{} failed to parse: {e}", program.name));
    let mut resolver = Folders(vec![program.folder.clone()]);
    let mut flow = luagee_aot::compile::flow::Flow::new(hir, main, &mut resolver);
    flow.meet_strangers(&options.varies, options.exits_everywhere);
    flow.vouched.clone_from(&options.unreached);
    flow.run();
    let parity = u32::from(odd);
    let mut hot = BTreeSet::new();
    for (f, func) in flow.hir.funcs.iter().enumerate() {
        if !flow.infos[f].reached {
            continue;
        }
        if func.line % 2 == parity {
            let src = &flow.hir.chunks[func.chunk].source;
            let src = src.strip_prefix(b"@").unwrap_or(src);
            if let Ok(src) = std::str::from_utf8(src) {
                hot.insert((src.to_owned(), func.line));
            }
        }
    }
    hot
}

/// Checks `programs` against the interpreter in open selective-compilation mode, once compiling only
/// odd-lined functions and once compiling only even-lined functions, verifying exact output and
/// exact fuel parity (for programs that do not observe GC) across `settings`.
pub fn check_half_modes(
    tag: &str,
    programs: &[Program],
    options: &Options,
    settings: &[&[(&str, &str)]],
) {
    let expected: Vec<_> = each(programs, |program| {
        let (ended, fuel) = program.interpret_counting();
        (ended, fuel, !source_observes_gc(&program.text))
    });
    for (side, odd) in [("half_odd", true), ("half_even", false)] {
        let batch = Batch::build_half(&format!("{tag}_{side}"), programs, options, odd);
        let differences = each(
            &programs.iter().zip(&expected).collect::<Vec<_>>(),
            |&(program, (want_end, want_fuel, check_fuel))| {
                settings
                    .iter()
                    .filter_map(|setting| {
                        let (got_end, got_fuel) = if options.fuel {
                            let (e, f) = batch.run_counting(program, setting);
                            (e, Some(f))
                        } else {
                            (batch.run(program, setting), None)
                        };
                        let diff = want_end.difference(&got_end).or_else(|| {
                            got_fuel
                                .filter(|&f| *check_fuel && f != *want_fuel)
                                .map(|f| format!("{f} units spent, expected {want_fuel}"))
                        })?;
                        Some(format!("{tag}/{side}/{} {setting:?}: {diff}", program.name))
                    })
                    .collect::<Vec<_>>()
            },
        )
        .concat();
        assert!(
            differences.is_empty(),
            "{tag}/{side}: {} mismatches:\n{}",
            differences.len(),
            differences.join("\n")
        );
    }
}

/// Checks `programs` against the interpreter across plain closed mode, exact `--fuel` closed mode, and `--open` mode.
pub fn check_all_modes(tag: &str, programs: &[Program]) {
    let modes = [
        (
            "plain",
            Options {
                closed: true,
                ..Options::default()
            },
            false,
        ),
        (
            "fuel",
            Options {
                fuel: true,
                closed: true,
                ..Options::default()
            },
            true,
        ),
        (
            "open",
            Options {
                open: true,
                ..Options::default()
            },
            false,
        ),
    ];
    let expected: Vec<_> = programs.iter().map(Program::interpret_counting).collect();
    for (mode, options, check_fuel) in modes {
        let batch = Batch::build(&format!("{tag}_{mode}"), programs, &options);
        for (program, (want_end, want_fuel)) in programs.iter().zip(&expected) {
            if check_fuel {
                let (got_end, got_fuel) = batch.run_counting(program, PLAIN);
                assert_eq!(
                    want_end.difference(&got_end),
                    None,
                    "{tag}/{mode}/{}: output mismatch",
                    program.name
                );
                assert_eq!(
                    got_fuel, *want_fuel,
                    "{tag}/{mode}/{}: fuel mismatch (aot={got_fuel}, interp={want_fuel})",
                    program.name
                );
            } else {
                let got_end = batch.run(program, PLAIN);
                assert_eq!(
                    want_end.difference(&got_end),
                    None,
                    "{tag}/{mode}/{}: output mismatch",
                    program.name
                );
            }
        }
    }
}

/// Compiled code hands over to the evaluator where something it went by is true no more. Here it does so at every so
/// many of all the places where that is possible, though nothing changed: programs must end as they do where all their
/// code is known, and spend as much as where they are never left.
pub fn check_left_everywhere(name: &str, programs: &[Program]) {
    const EVERY: [&str; 4] = ["1", "2", "3", "7"];
    let closed = Options {
        fuel: true,
        closed: true,
        ..Options::default()
    };
    let left = Options {
        open: true,
        closed: false,
        exits_everywhere: true,
        ..closed.clone()
    };
    let known = Batch::build(&format!("{name}_known"), programs, &closed);
    let batch = Batch::build(&format!("{name}_left"), programs, &left);
    let differences = each(programs, |program| {
        let ended = known.run(program, PLAIN);
        let never = u32::MAX.to_string();
        let spent = batch
            .run_counting(program, &[("LUAGEE_AOT_LEAVE", &never)])
            .1;
        let observes_gc = source_observes_gc(&program.text);
        let differs = |every: &str| {
            let (other, units) = batch.run_counting(program, &[("LUAGEE_AOT_LEAVE", every)]);
            let what = ended.difference(&other);
            let what = what.or_else(|| {
                (!observes_gc && units != spent)
                    .then(|| format!("{units} units were spent, and not {spent}"))
            })?;
            Some(format!("{}, left every {every}: {what}", program.name))
        };
        let settings = [never.as_str()].into_iter().chain(EVERY);
        settings.filter_map(differs).collect::<Vec<_>>()
    });
    let differences = differences.concat();
    assert!(
        differences.is_empty(),
        "{} ended otherwise:\n{}",
        differences.len(),
        differences.join("\n")
    );
}

/// The variables of a function that runs once are the only ones there are to compiled code, and a branch the program
/// never takes is nothing to it. Loaded code runs the one again, with variables of its own, and has the other taken:
/// programs must do as such functions and branches what they do on the interpreter.
pub fn check_where_loaded_code_asks(name: &str, programs: &[Program]) {
    let ways = [
        ("again", "function all(yes, ...) ", " end all()"),
        (
            "in a branch",
            "function all(yes, ...) if yes then ",
            " end end all() all()",
        ),
    ];
    let asked = |program: &Program| {
        ways.map(|(what, begins, ends)| Program {
            name: format!("{} {what}", program.name),
            text: [
                begins.as_bytes(),
                &program.text,
                ends.as_bytes(),
                b"\nassert(loadstring('all(true) --' .. tostring(1)))()\n",
            ]
            .concat(),
            ..program.clone()
        })
    };
    let programs: Vec<Program> = programs.iter().flat_map(asked).collect();
    let batch = Batch::build(&format!("{name}_asked"), &programs, &Options::default());
    batch.check(&programs, Program::interpret, &[PLAIN, STRESS]);
}

/// Numbers that are the same on every run (xorshift64*).
pub struct Dice(u64);

impl Dice {
    pub fn new(seed: u64) -> Dice {
        Dice(0x9e37_79b9_7f4a_7c15 ^ seed)
    }

    /// The seeds of so many random programs. `LUAGEE_AOT_DICE=N` tries others: those from N on.
    pub fn seeds(count: u64) -> std::ops::Range<u64> {
        let first = std::env::var("LUAGEE_AOT_DICE")
            .map_or(1, |first| first.parse().expect("LUAGEE_AOT_DICE: a number"));
        first..first + count
    }

    pub fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % sides
    }

    pub fn pick(&mut self, from: &[&'static str]) -> &'static str {
        from[self.roll(from.len())]
    }
}

/// Applies `work` to every item, as many at once as the machine has processors.
pub fn each<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(items.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let worker = || {
                while let Some((i, item)) = Some(next.fetch_add(1, Ordering::Relaxed))
                    .and_then(|i| Some((i, items.get(i)?)))
                {
                    let result = work(item);
                    results
                        .lock()
                        .expect("no worker panicked")
                        .push((i, result));
                }
            };
            std::thread::Builder::new()
                .stack_size(STACK)
                .spawn_scoped(scope, worker)
                .expect("a worker");
        }
    });
    let mut results = results.into_inner().expect("no worker panicked");
    results.sort_by_key(|(i, _)| *i);
    results.into_iter().map(|(_, result)| result).collect()
}
