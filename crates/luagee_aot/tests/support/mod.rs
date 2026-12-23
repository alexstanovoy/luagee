//! Compiles Lua programs into one executable and runs them; the interpreter runs the same ones, for comparison.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use luagee_aot::compile::emit::Options;
use luagee_aot::compile::project::Build;
use luagee_aot::compile::{Folders, Source, compile};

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
/// Everything dead is collected at every chance.
pub const STRESS: &[(&str, &str)] = &[("LUAGEE_AOT_STRESS", "1")];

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

    /// The Rust the compiler makes of it, or its errors.
    pub fn translate(&self, options: &Options) -> Result<String, String> {
        let main = Source {
            name: format!("@{}", self.chunk).into_bytes(),
            text: self.text.clone(),
        };
        let compiled = compile(&main, &mut Folders(vec![self.folder.clone()]), options);
        compiled.map_err(|errors| errors.iter().map(|error| format!("{error}\n")).collect())
    }

    /// Runs it on the interpreter.
    pub fn interpret(&self) -> Ended {
        self.interpret_counting().0
    }

    /// Runs it on the interpreter; the fuel it spent is returned too.
    pub fn interpret_counting(&self) -> (Ended, u64) {
        self.interpret_within(luagee::Limits::DEFAULT)
    }

    /// The same under some limits, but for the fuel's.
    pub fn interpret_within(&self, limits: luagee::Limits) -> (Ended, u64) {
        let limits = limits
            .with_fuel_per_call(1 << 40)
            .with_fuel_per_tick(1 << 40);
        let mut lua = luagee::Lua::new(
            limits,
            luagee::Keys {
                hash: [0; 2],
                random: 0,
            },
        )
        .expect("an interpreter");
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
        let spent = (1 << 40) - lua.tick_fuel_left();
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

/// An executable that holds several programs.
pub struct Batch(PathBuf);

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
    /// Compiles programs; `name` keeps apart what tests that run side by side build.
    pub fn build(name: &str, programs: &[Program], options: &Options) -> Batch {
        let translated = each(programs, |program| {
            (program.name.clone(), program.translate(options))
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
        let texts: Vec<(String, String)> = translated
            .into_iter()
            .filter_map(|(name, text)| Some((name, text.ok()?)))
            .collect();
        // What all programs need of the runtime is the same but for the fuel, and built once for all tests. Cargo builds one
        // project at a time in a target folder, so tests that run side by side may have a folder for each group of them.
        let group = std::env::var("LUAGEE_AOT_GROUP").unwrap_or_default();
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("aot")
            .join(group);
        let shared = if options.fuel {
            "target_fuel"
        } else {
            "target"
        };
        let build = Build {
            name: format!("test-{name}"),
            target: folder.join(shared),
            folder: folder.join(name),
            level: 1,
            whole: false,
            processor: "native".to_owned(),
            system: std::env::var("LUAGEE_AOT_TARGET").ok(),
            fuel: options.fuel,
        };
        build.write(&texts).expect("the project's files");
        let built = build
            .run()
            .unwrap_or_else(|e| panic!("the generated code does not build:\n{e}"));
        Batch(prepared(built))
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

    /// Runs a program that may map so many bytes of memory besides its stack, where the system can hold it to that.
    pub fn run_within(&self, room: usize, program: &Program, variables: &[(&str, &str)]) -> Ended {
        if cfg!(not(target_os = "linux")) || std::env::var_os("LUAGEE_AOT_RUNNER").is_some() {
            return self.run(program, variables);
        }
        let mapped = (luagee_aot::host::stack_size(&luagee::Limits::DEFAULT) + room) >> 10;
        let mut command = Command::new("sh");
        let limited = format!("ulimit -v {mapped} && exec \"$0\" \"$@\"");
        command.args(["-c", &limited]).arg(&self.0);
        // Else glibc reserves 128 MiB for each thread, of which hardly anything is used.
        command.env("MALLOC_ARENA_MAX", "1");
        self.finish(command, program, variables).0
    }

    /// Runs a program; what it wrote to its error output is returned too.
    fn run_saying(&self, program: &Program, variables: &[(&str, &str)]) -> (Ended, String) {
        // Elsewhere than on this system another program runs it, and is told the variables: `wasmtime run`.
        let command = match std::env::var("LUAGEE_AOT_RUNNER") {
            Err(_) => Command::new(&self.0),
            Ok(runner) => {
                let mut words = runner.split_whitespace();
                let mut command = Command::new(words.next().expect("a runner"));
                command.args(words);
                command.args(
                    variables
                        .iter()
                        .map(|(name, value)| format!("--env={name}={value}")),
                );
                command.arg(&self.0);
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
        command
            .arg(&program.name)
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
    fn difference(&self, other: &Ended) -> Option<String> {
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
