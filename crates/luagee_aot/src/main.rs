//! `luagee-aot`: compiles a Lua program ahead of time.
#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use luagee_aot::compile::{
    Folders, Given, Host, Source, compile, compile_hosted, emit::Options, project::Build,
};

const USAGE: &str = "\
usage: luagee-aot [options] FILE.lua...

  -o PATH        write the executable to PATH (default: the file's name without its extension)
  --emit         print the generated Rust instead of building it
  --path DIR     look for modules in DIR too, after the file's own folder (repeatable)
  --project DIR  keep the generated Cargo project in DIR, and build one executable for every FILE
  --fuel         count fuel at every call and loop round
  --memory BYTES the most memory the program may hold, when LUAGEE_AOT_MEMORY says nothing else (default 268435456)
  --modules COUNT
                 how many sources it may load in its whole life, if it loads code nobody knows (default 2048)
  --math-mode NAME
                 how `^`, sines, logarithms and their kin are evaluated, when LUAGEE_AOT_MATH says nothing else:
                 deterministic, the same everywhere (default), or native, by the system's own functions
  --closed       refuse a program that loads code nobody knows before it runs, instead of having it bring what runs such
                 code (that is told in notes)
  --unreached FILE:LINE
                 the program never gets to this call: what it would load need not be known, and to get there is an error
                 (repeatable)
  --open         have it bring that in any case
  --varies NAMES the globals and fields such code is likely to change, between commas: `OnTick,Config.debug`. Then no
                 compiled code counts on them, so that a change makes nothing slower
  --trace        keep the calls under way, for the traceback of errors a Rust host sees
  --give NAMES   globals the Rust host sets before the program runs, between commas (with --emit)
  --take NAMES   globals the host reads, and functions it calls. A program with a host is refused if it loads code
                 nobody knows, unless --open is given, too
  -O LEVEL       optimisation level, 0 to 3 (default 3)
  --cpu NAME     the processor to compile for, as rustc names it (default native: this machine's)
  --target NAME  the system to compile for, as rustc names it (default: this one)
";

/// The errors printed of one program: one value that can be anything makes many.
const SHOWN: usize = 20;

struct Args {
    files: Vec<PathBuf>,
    output: Option<PathBuf>,
    emit: bool,
    paths: Vec<PathBuf>,
    project: Option<PathBuf>,
    options: Options,
    host: Option<Host>,
    level: u8,
    processor: String,
    system: Option<String>,
}

fn parse() -> Option<Args> {
    let mut args = Args {
        files: Vec::new(),
        output: None,
        emit: false,
        paths: Vec::new(),
        project: None,
        options: Options::default(),
        host: None,
        level: 3,
        processor: "native".to_owned(),
        system: None,
    };
    let mut given = std::env::args_os().skip(1);
    while let Some(arg) = given.next() {
        match arg.to_str() {
            Some("-o") => args.output = Some(given.next()?.into()),
            Some("--emit") => args.emit = true,
            Some("--path") => args.paths.push(given.next()?.into()),
            Some("--project") => args.project = Some(given.next()?.into()),
            Some("--fuel") => args.options.fuel = true,
            Some("--memory") => {
                args.options.limits.memory = given.next()?.to_str()?.parse().ok()?;
            }
            Some("--modules") => {
                args.options.limits.module_count = given.next()?.to_str()?.parse().ok()?;
            }
            Some("--math-mode") => {
                args.options.limits.math_mode = luagee_aot::rt::math_mode(given.next()?.to_str()?)?;
            }
            Some("--trace") => args.options.trace = true,
            Some("--closed") => args.options.closed = true,
            Some("--open") => args.options.open = true,
            Some("--varies") => {
                let names = given.next()?.into_string().ok()?;
                let names = names.split(',').map(str::to_owned);
                args.options.varies.extend(names);
            }
            Some("--unreached") => {
                let place = given.next()?.into_string().ok()?;
                let (file, line) = place.rsplit_once(':')?;
                args.options
                    .unreached
                    .push((file.to_owned(), line.parse().ok()?));
            }
            Some("--give") => {
                let names = given.next()?.into_string().ok()?;
                let gives = names
                    .split(',')
                    .map(|name| (name.to_owned(), Given::Anything));
                args.host.get_or_insert_default().gives.extend(gives);
            }
            Some("--take") => {
                let names = given.next()?.into_string().ok()?;
                args.host
                    .get_or_insert_default()
                    .takes
                    .extend(names.split(',').map(str::to_owned));
            }
            Some("-O") => {
                args.level = given
                    .next()?
                    .to_str()?
                    .parse()
                    .ok()
                    .filter(|level| *level <= 3)?
            }
            Some("--cpu") => args.processor = name(given.next()?)?,
            Some("--target") => args.system = Some(name(given.next()?)?),
            Some(option) if option.starts_with('-') => return None,
            _ => args.files.push(arg.into()),
        }
    }
    (!args.files.is_empty()).then_some(args)
}

/// What rustc calls a processor or a system.
fn name(given: OsString) -> Option<String> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "._-+".contains(c);
    given
        .into_string()
        .ok()
        .filter(|name| !name.is_empty() && !name.starts_with('-') && name.chars().all(is_plain))
}

fn main() -> ExitCode {
    if std::env::args_os().any(|arg| arg == "--help" || arg == "-h") {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let Some(args) = parse() else {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

/// Whether an executable may take a file's place: there is no such file, or it is an executable itself.
fn may_be_replaced(file: &Path) -> bool {
    match File::open(file) {
        Ok(file) => is_executable(file).unwrap_or(false),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

fn is_executable(mut file: File) -> std::io::Result<bool> {
    let mut start = [0; 4];
    file.read_exact(&mut start)?;
    if !start.starts_with(b"MZ") {
        // ELF, WebAssembly and macOS.
        return Ok([*b"\x7fELF", *b"\0asm", *b"\xcf\xfa\xed\xfe"].contains(&start));
    }
    // For Windows two letters are little to go by: the place they lead to has a header of its own.
    let mut header = [0; 4];
    file.seek(SeekFrom::Start(0x3c))?;
    file.read_exact(&mut header)?;
    file.seek(SeekFrom::Start(u32::from_le_bytes(header).into()))?;
    file.read_exact(&mut header)?;
    Ok(header == *b"PE\0\0")
}

/// Whether two paths lead to one file.
fn is_same(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Puts an executable in a file's place in one step: whoever looks finds the old one or the new one, all of it.
fn put(built: &Path, output: &Path) -> std::io::Result<()> {
    // What a link leads to is replaced, not the link.
    let output = &output.canonicalize().unwrap_or(output.to_owned());
    let mut name = OsString::from(".");
    name.push(output.file_name().unwrap_or_default());
    name.push(format!(".{}", std::process::id()));
    let beside = output.with_file_name(name);
    // It is new, so nobody else's.
    File::create_new(&beside)?;
    let done = std::fs::copy(built, &beside).and_then(|_| std::fs::rename(&beside, output));
    if done.is_err() {
        std::fs::remove_file(&beside).ok();
    }
    done
}

fn run(args: &Args) -> Result<(), String> {
    let limits = args.options.limits.validate();
    limits.map_err(|error| error.to_string())?;
    let prints = args.emit || args.host.is_some();
    let output = args.output.clone();
    let output = output.unwrap_or_else(|| args.files[0].with_extension(""));
    if !prints && !may_be_replaced(&output) {
        return Err(format!(
            "{} is there already, and is no executable: name another file with -o",
            output.display()
        ));
    }
    if !prints && args.files.iter().any(|file| is_same(file, &output)) {
        return Err(format!(
            "{} is what is to be compiled: name another file with -o",
            output.display()
        ));
    }
    let mut programs = Vec::new();
    let mut any_open = false;
    let mut failures = Vec::new();
    for file in &args.files {
        match translate(file, args) {
            Ok((text, open)) => {
                any_open |= open;
                programs.push((file.to_string_lossy().into_owned(), text));
            }
            Err(message) => failures.push(message),
        }
    }
    if !failures.is_empty() {
        return Err(failures.join("\n"));
    }
    if prints {
        let mut out = std::io::stdout().lock();
        let printed = programs
            .iter()
            .try_for_each(|(_, text)| out.write_all(text.as_bytes()));
        return printed.map_err(|e| format!("cannot print the program: {e}"));
    }
    let folder = args
        .project
        .clone()
        .unwrap_or_else(|| output.with_extension("aot"));
    let build = Build {
        name: "program".to_owned(),
        target: folder.join("target"),
        folder,
        level: args.level,
        whole: args.project.is_none(),
        processor: args.processor.clone(),
        system: args.system.clone(),
        fuel: args.options.fuel,
        open: any_open,
    };
    build
        .write(&programs)
        .map_err(|e| format!("cannot write the project: {e}"))?;
    let built = build
        .run()
        .map_err(|e| format!("the generated program does not build: {e}"))?;
    put(&built, &output).map_err(|e| format!("cannot write {}: {e}", output.display()))
}

fn translate(file: &Path, args: &Args) -> Result<(String, bool), String> {
    let text = std::fs::read(file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let main = Source {
        name: format!("@{name}").into_bytes(),
        text,
    };
    let own = file.parent().unwrap_or(Path::new("")).to_owned();
    let mut folders = Folders(
        std::iter::once(own)
            .chain(args.paths.iter().cloned())
            .collect(),
    );
    let compiled = match &args.host {
        Some(host) => compile_hosted(host, Some(&main), &[], &mut folders, &args.options),
        None => compile(&main, &mut folders, &args.options),
    };
    let compiled = compiled.map_err(|errors| listed("error", &errors))?;
    if !compiled.loads.is_empty() {
        eprintln!("{}", listed("note", &compiled.loads));
    }
    Ok((compiled.text, compiled.open))
}

fn listed(kind: &str, all: &[luagee_aot::compile::Error]) -> String {
    let shown = all.iter().take(SHOWN);
    let mut lines: Vec<String> = shown.map(|e| format!("{kind}: {e}")).collect();
    if all.len() > SHOWN {
        lines.push(format!("and {} more like these", all.len() - SHOWN));
    }
    lines.join("\n")
}
