//! The compiler: Lua source to the source of one Rust module.
//!
//! [`hir`] resolves names, [`flow`] finds what every place can hold, and the emitter prints Rust that uses it. A
//! program is closed when it is compiled: every chunk it can load is found and compiled with it, or it is an
//! [`Error`] that names the file, the line and the expression.

pub mod emit;
pub mod facts;
pub mod flow;
pub mod hir;
mod map;
pub mod plan;
pub mod project;
mod set;
pub mod ty;

use std::fmt;
use std::path::{Path, PathBuf};

pub use flow::host::{Given, Host};
use hir::{Expr, Field, FuncId, Hir, Kind};

/// A chunk's name, as Lua gives it to a loader (`@file`), and its text.
#[derive(Clone, Debug)]
pub struct Source {
    pub name: Vec<u8>,
    pub text: Vec<u8>,
}

/// Where a program's other chunks are.
pub trait Resolver {
    /// The module `require` names.
    fn module(&mut self, name: &str) -> Option<Source>;
    /// The file `dofile` and `loadfile` name.
    fn file(&mut self, path: &str) -> Option<Source>;
    /// The names of all modules that begin with `stem`, for a `require` that only knows so much of the name.
    fn modules(&mut self, _stem: &str) -> Option<Vec<String>> {
        None
    }
    /// The same for the files `dofile` and `loadfile` name.
    fn files(&mut self, _stem: &str) -> Option<Vec<String>> {
        None
    }
}

/// Modules in folders: `a.b` is `a/b.lua`. As with the interpreter's loader, no name leads out of a
/// folder: a program's source does not choose which other files of the machine it is compiled on it gets to see.
#[derive(Clone, Debug, Default)]
pub struct Folders(pub Vec<PathBuf>);

impl Folders {
    /// The empty path, which a file named without a folder is in, is the current one.
    fn roots(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().map(|root| {
            if root.as_os_str().is_empty() {
                Path::new(".")
            } else {
                root
            }
        })
    }

    fn find(&self, paths: &[String], name: &str) -> Option<Source> {
        let read = |root: &Path, path: &String| {
            let within = path.parse::<luagee_core::ModuleName>().is_ok();
            let path = root.join(path).canonicalize().ok().filter(|_| within)?;
            let inside = path.starts_with(root.canonicalize().ok()?);
            std::fs::read(path).ok().filter(|_| inside)
        };
        let mut roots = self.roots();
        let text = roots.find_map(|root| paths.iter().find_map(|path| read(root, path)))?;
        Some(Source {
            name: format!("@{name}").into_bytes(),
            text,
        })
    }

    /// The Lua files whose paths begin with `stem`, which names their folder.
    fn beginning(&self, stem: &str) -> Vec<String> {
        let (folder, start) = stem
            .rsplit_once('/')
            .map_or(("", stem), |(folder, start)| (folder, start));
        let mut found = Vec::new();
        if !folder.is_empty() && folder.parse::<luagee_core::ModuleName>().is_err() {
            return found;
        }
        for entry in self
            .roots()
            .filter_map(|root| std::fs::read_dir(root.join(folder)).ok())
            .flatten()
            .flatten()
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(start) && name.ends_with(".lua") && !name.starts_with('.') {
                found.push(if folder.is_empty() {
                    name
                } else {
                    format!("{folder}/{name}")
                });
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }
}

impl Resolver for Folders {
    fn module(&mut self, name: &str) -> Option<Source> {
        let path = name.replace('.', "/");
        let module: luagee_core::ModuleName = path.parse().ok()?;
        self.find(&[module.file()], &path)
    }

    /// A path, or a module's name, as the interpreter takes it.
    fn file(&mut self, path: &str) -> Option<Source> {
        self.find(
            &[path.to_owned(), format!("{}.lua", path.replace('.', "/"))],
            path,
        )
    }

    fn modules(&mut self, stem: &str) -> Option<Vec<String>> {
        let found = self.beginning(&stem.replace('.', "/"));
        Some(
            found
                .iter()
                .map(|path| path.trim_end_matches(".lua").replace('/', "."))
                .collect(),
        )
    }

    fn files(&mut self, stem: &str) -> Option<Vec<String>> {
        let found = self.beginning(stem);
        let bare = |path: &String| path.trim_end_matches(".lua").to_owned();
        Some(
            found
                .iter()
                .flat_map(|path| [path.clone(), bare(path)])
                .collect(),
        )
    }
}

/// Why a program cannot be compiled ahead of time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub file: String,
    pub line: u32,
    pub message: String,
}

impl Error {
    /// What is wrong with the expression numbered `site` of a function.
    fn at(hir: &Hir, f: FuncId, site: usize, what: &str) -> Error {
        let func = &hir.funcs[f];
        let (line, message) = match func.body.find(site) {
            Some(e) => (e.line, format!("{what}: `{}`", Shown(hir, e))),
            None => (func.line, what.to_owned()),
        };
        Error {
            file: hir.chunks[func.chunk].shown.clone(),
            line,
            message,
        }
    }
}

impl Error {
    /// What is wrong with a source that does not parse: the interpreter's words begin with the place.
    fn unparsed(source: &Source, worded: &str) -> Error {
        let file = luagee_core::chunk_id(&source.name);
        let placed = worded
            .strip_prefix(&file)
            .and_then(|rest| rest.strip_prefix(':')?.split_once(": "));
        let (line, message) = placed
            .and_then(|(line, message)| Some((line.parse().ok()?, message)))
            .unwrap_or((0, worded));
        Error {
            message: message.to_owned(),
            file,
            line,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.file, self.line, self.message)
    }
}

impl std::error::Error for Error {}

/// A chunk a host loads by itself.
#[derive(Clone, Debug)]
pub struct Entry {
    pub source: Source,
    /// It runs with globals of its own, that fall back to the program's.
    pub own_globals: bool,
}

/// A program in Rust.
#[derive(Clone, Debug)]
pub struct Compiled {
    /// The source of a module, whose `PROGRAM` the runtime starts or a host opens.
    pub text: String,
    /// The files that go with it, by name, if `Options::files` asked for them: they belong in the same folder.
    pub files: Vec<(String, String)>,
    /// Why the program loads code only a run can tell, if it does: it brings along what runs that.
    pub loads: Vec<Error>,
    /// Whether the program was compiled in open mode and needs feature `open` of `luagee_aot_rt`.
    pub open: bool,
}

/// Compiles chunks for a host to load and call. A `main` chunk, if there is one, is what the host runs first, and once.
///
/// A program that loads what nobody knows yet is refused, unless the host says that it loads more, or the options that
/// the program may: to run code from elsewhere is nothing a host should come by unasked.
///
/// # Errors
///
/// As [`compile`].
pub fn compile_hosted(
    host: &Host,
    main: Option<&Source>,
    entries: &[Entry],
    resolver: &mut dyn Resolver,
    options: &emit::Options,
) -> Result<Compiled, Vec<Error>> {
    let nothing = Source {
        name: b"=host".to_vec(),
        text: Vec::new(),
    };
    let sources: Vec<&Source> = [main.unwrap_or(&nothing)]
        .into_iter()
        .chain(entries.iter().map(|entry| &entry.source))
        .collect();
    let world = match host.loads_more || options.open {
        true => World::Open,
        false => World::Closed,
    };
    if world == World::Closed && options.hot.is_some() {
        return Err(vec![closed_hot_error(&sources[0].name)]);
    }
    in_world(world, resolver, |resolver, open| {
        let (hir, functions) = read(&sources, host.limits).map_err(AttemptErr::Fatal)?;
        let mut flow = flow::Flow::new(hir, functions[0], resolver);
        let chunks = entries.iter().zip(&functions[1..]);
        let chunks: Vec<_> = chunks
            .map(|(entry, f)| (*f, &entry.source, entry.own_globals))
            .collect();
        flow.open_host(host, &chunks);
        meet(&mut flow, open, options);
        finish(flow, options)
    })
}

/// Compiles a program: its main chunk, and every chunk that can load.
///
/// What it loads that nobody can know yet is left to the run, unless the options say that it must not be; then it is an
/// error, as is source that does not compile.
///
/// # Errors
///
/// Those.
pub fn compile(
    main: &Source,
    resolver: &mut dyn Resolver,
    options: &emit::Options,
) -> Result<Compiled, Vec<Error>> {
    let world = match (options.open, options.closed) {
        (true, _) => World::Open,
        (_, true) => World::Closed,
        _ => World::AsNeeded,
    };
    if world == World::Closed && options.hot.is_some() {
        return Err(vec![closed_hot_error(&main.name)]);
    }
    in_world(world, resolver, |resolver, open| {
        let (hir, functions) =
            read(&[main], luagee_core::Limits::default()).map_err(AttemptErr::Fatal)?;
        let mut flow = flow::Flow::new(hir, functions[0], resolver);
        meet(&mut flow, open, options);
        finish(flow, options)
    })
}

fn closed_hot_error(name: &[u8]) -> Error {
    Error {
        file: luagee_core::chunk_id(name),
        line: 0,
        message: "selective compilation (`hot`) requires open mode".to_owned(),
    }
}

/// Tells the analysis whether the program may load code nobody knows.
fn meet(flow: &mut flow::Flow<'_>, open: bool, options: &emit::Options) {
    if open {
        flow.meet_strangers(&options.varies, options.exits_everywhere);
    }
}

/// Reads the sources a program begins with: the function of each.
fn read(
    sources: &[&Source],
    limits: luagee_core::Limits,
) -> Result<(Hir, Vec<FuncId>), Vec<Error>> {
    let mut hir = Hir {
        limits,
        ..Hir::default()
    };
    let (mut functions, mut errors) = (Vec::new(), Vec::new());
    for source in sources {
        match hir.add_chunk(&source.text, &source.name) {
            Ok(f) => functions.push(f),
            Err(message) => errors.push(Error::unparsed(source, &message)),
        }
    }
    if errors.is_empty() {
        Ok((hir, functions))
    } else {
        Err(errors)
    }
}

/// Whether a program may load code nobody knows when it is compiled.
#[derive(Clone, Copy, PartialEq, Eq)]
enum World {
    Closed,
    Open,
    /// If it does so. That is only tried once it is refused as one that does not: so a program that needs nothing of it
    /// has nothing of it.
    AsNeeded,
}

enum AttemptErr {
    /// Refused in closed mode because dynamic code loading was found; `World::AsNeeded` retries open.
    Refused(Vec<Error>),
    /// Parse or option error that must not trigger a fallback retry.
    Fatal(Vec<Error>),
}

fn in_world(
    world: World,
    resolver: &mut dyn Resolver,
    attempt: impl Fn(&mut dyn Resolver, bool) -> Result<emit::Printed, AttemptErr>,
) -> Result<Compiled, Vec<Error>> {
    let mut loads = Vec::new();
    if world != World::Open {
        match attempt(resolver, false) {
            Ok(emit::Printed { text, files }) => {
                return Ok(Compiled {
                    text,
                    files,
                    loads,
                    open: false,
                });
            }
            Err(AttemptErr::Fatal(errors)) => return Err(errors),
            Err(AttemptErr::Refused(refused)) if world == World::Closed => return Err(refused),
            Err(AttemptErr::Refused(refused)) => loads = refused,
        }
    }
    let emit::Printed { text, files } = attempt(resolver, true).map_err(|err| match err {
        AttemptErr::Refused(errors) | AttemptErr::Fatal(errors) => errors,
    })?;
    Ok(Compiled {
        text,
        files,
        loads,
        open: true,
    })
}

fn finish(mut flow: flow::Flow<'_>, options: &emit::Options) -> Result<emit::Printed, AttemptErr> {
    flow.vouched.clone_from(&options.unreached);
    flow.run();
    if !flow.failures.is_empty() {
        // A value nobody knows leads to doubts all over a program: they are of interest once nothing is certain to fail.
        let certain = flow.failures.iter().any(|failure| failure.certain);
        let failures = flow
            .failures
            .iter()
            .filter(|failure| failure.certain == certain);
        let mut errors: Vec<Error> = failures
            .map(|failure| Error::at(&flow.hir, failure.f, failure.site, &failure.what))
            .collect();
        errors.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
        return Err(AttemptErr::Refused(errors));
    }
    let plan = plan::Plan::new(&flow);
    emit::program_checked(&flow, &plan, options).map_err(AttemptErr::Fatal)
}

/// An expression as a message quotes it.
struct Shown<'a>(&'a Hir, &'a Expr);

impl fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Shown(hir, e) = self;
        let of = |e| Shown(hir, e);
        let list = |f: &mut fmt::Formatter<'_>, items: &[Expr]| {
            for (i, item) in items.iter().enumerate() {
                write!(f, "{}{}", if i > 0 { ", " } else { "" }, Shown(hir, item))?;
            }
            Ok(())
        };
        let text = String::from_utf8_lossy;
        match &e.kind {
            Kind::Nil => write!(f, "nil"),
            Kind::Bool(b) => write!(f, "{b}"),
            Kind::Num(n) => write!(f, "{}", luagee_core::number::format(*n)),
            Kind::Str(s) => write!(f, "{:?}", text(s)),
            Kind::Dots => write!(f, "..."),
            Kind::Func(_) => write!(f, "function"),
            Kind::Table(fields) if fields.iter().all(|f| matches!(f, Field::Keyed(..))) => {
                write!(f, "{{}}")
            }
            Kind::Table(_) => write!(f, "{{...}}"),
            Kind::Var(var) => write!(f, "{}", text(&hir.vars[*var].name)),
            Kind::Global(name) => write!(f, "{}", text(name)),
            Kind::Index(o, k) => match &k.kind {
                Kind::Str(name) => write!(f, "{}.{}", of(o), text(name)),
                _ => write!(f, "{}[{}]", of(o), of(k)),
            },
            Kind::Call(callee, args) => {
                write!(f, "{}(", of(callee))?;
                list(f, args)?;
                write!(f, ")")
            }
            Kind::Method(o, name, args) => {
                write!(f, "{}:{}(", of(o), text(name))?;
                list(f, args)?;
                write!(f, ")")
            }
            Kind::Binary(op, a, b) => {
                let op = match op {
                    hir::BinOp::Add => "+",
                    hir::BinOp::Sub => "-",
                    hir::BinOp::Mul => "*",
                    hir::BinOp::Div => "/",
                    hir::BinOp::Mod => "%",
                    hir::BinOp::Pow => "^",
                    hir::BinOp::Eq => "==",
                    hir::BinOp::Ne => "~=",
                    hir::BinOp::Lt => "<",
                    hir::BinOp::Le => "<=",
                    hir::BinOp::Gt => ">",
                    _ => ">=",
                };
                write!(f, "{} {op} {}", of(a), of(b))
            }
            Kind::And(a, b, _) => write!(f, "{} and {}", of(a), of(b)),
            Kind::Or(a, b, _) => write!(f, "{} or {}", of(a), of(b)),
            Kind::Concat(parts) => {
                for (i, part) in parts.iter().enumerate() {
                    write!(f, "{}{}", if i > 0 { " .. " } else { "" }, of(part))?;
                }
                Ok(())
            }
            Kind::Not(a) => write!(f, "not {}", of(a)),
            Kind::Neg(a) => write!(f, "-{}", of(a)),
            Kind::Len(a) => write!(f, "#{}", of(a)),
            Kind::One(a) => write!(f, "({})", of(a)),
        }
    }
}
