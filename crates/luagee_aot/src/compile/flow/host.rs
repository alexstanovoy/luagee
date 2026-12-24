//! The world around a program that another program runs.
//!
//! A host can give any value, and may call or look into anything it is given, but it changes no table it did not make.
//! One place stands for all it holds, and one class for all tables of its own, whose fields are one place too. What it
//! takes from the program by name (its hooks, its chunks) is given to it from the start; everything else a function or a
//! table must be handed over for.
//!
//! A program that loads code nobody knows yet is in a world of the same kind, but an open one: such code has the
//! globals, the library and through `debug.getinfo` every function, and may do with all of that what any code may. So
//! what gets there is no longer told apart: each table that does joins the one class, and each function is one that
//! anybody calls with anything, in any environment. What never gets there is known as well as in any other program.

use super::super::Source;
use super::super::hir::{FuncId, Name};
use super::super::ty::{self, BUILTIN, FUNC, FUNCTION, HOST, NIL, NUM, Num, Obj, STR, TABLE, Ty};
use super::builtins::builtin;
use super::{ClassId, Flow, GLOBALS, LocId, Many};
use crate::rt::{Value, lib};

/// What a host has under a name before the program runs.
#[derive(Clone, Debug, PartialEq)]
pub enum Given {
    /// Any value.
    Anything,
    /// This number.
    Number(f64),
    /// This text.
    Constant(Name),
    /// A function of its own, which can give anything.
    Function,
    /// Nothing, though the library has something there.
    Nothing,
    /// A function that always gives this text.
    Text(Name),
    /// A library function, by its library's name and its own.
    Library(String, String),
    /// Its own `require` or `dofile`, which runs the chunk the resolver finds for the name.
    Require,
    DoFile,
}

/// The host of a program: what it gives, and what it takes.
#[derive(Clone, Debug, Default)]
pub struct Host {
    /// By global name, or by a library's and a field's: `GetBot`, `string.gfind`.
    pub gives: Vec<(String, Given)>,
    /// The globals it reads and the functions it calls by name.
    pub takes: Vec<String>,
    /// Its functions give, and it calls the program's with, nothing but values of its own: never a table or a function
    /// that the program handed over. The more is known of what such a value is.
    pub gives_its_own: bool,
    /// It loads chunks at run time that the compiler was not told of, or lets the program do so.
    pub loads_more: bool,
    /// How large its sources may be, and how many variables their functions may capture.
    pub limits: luagee::Limits,
}

/// A host's places in the analysis.
pub struct Outside {
    host: Host,
    /// Everything it may hold, and what it gives of that.
    held: LocId,
    given: LocId,
    /// All tables of its own.
    pub class: ClassId,
    /// The chunks it loads, and the class of the globals each runs with when they are its own.
    pub chunks: Vec<(FuncId, Option<ClassId>)>,
    /// The metatable of such globals: what is not among them is looked for in the program's.
    fallback: ClassId,
}

impl Flow<'_> {
    /// Makes the places of a host that loads some chunks, each with globals of its own or the program's.
    pub fn open_host(&mut self, host: &Host, chunks: &[(FuncId, &Source, bool)]) {
        self.make_host(host, chunks);
        self.seed_host();
    }

    pub(super) fn make_host(&mut self, host: &Host, chunks: &[(FuncId, &Source, bool)]) {
        let held = self.new_loc();
        let given = if host.gives_its_own {
            self.new_loc()
        } else {
            held
        };
        let fields = if host.gives_its_own {
            self.new_loc()
        } else {
            held
        };
        let class = self.new_class(None);
        let fallback = self.new_class(None);
        let places = &mut self.classes[class];
        (places.elem, places.named, places.other, places.all) = (fields, fields, fields, fields);
        (places.listed, places.dynamic, places.computed, places.bare) = (true, true, true, true);
        let mut own = Vec::new();
        for &(f, source, owns) in chunks {
            // A file it loads by itself is the same chunk as the module by that name, and runs any number of times.
            self.sources.insert(
                (Name::from(&source.name[..]), Name::from(&source.text[..])),
                Ok(f),
            );
            self.infos[f].repeats = true;
            let globals = owns.then(|| self.new_class(None));
            own.push((f, globals));
        }
        self.outside = Some(Outside {
            host: host.clone(),
            held,
            given,
            class,
            chunks: own,
            fallback,
        });
    }

    /// From here on code that nobody knows may do anything with what it can reach.
    pub fn open_world(&mut self) {
        if self.outside.is_none() {
            self.open_host(&Host::default(), &[]);
        }
        let Some(outside) = &mut self.outside else {
            unreachable!("made just now");
        };
        outside.given = outside.held;
        let (class, held) = (outside.class, outside.held);
        (self.open, self.traced) = (true, true);
        (self.thrown, self.into, self.out) = (held, held, held);
        let library: Vec<ClassId> = (1..lib::TABLES).collect();
        self.unite(&[&[class], &library[..]].concat());
        self.seed_host();
    }

    /// What a value becomes once it is among what the outside holds: any of its tables, any function.
    pub(super) fn let_out(&mut self, ty: &Ty) -> Ty {
        let Some(class) = self.outside.as_ref().map(|outside| outside.class) else {
            return ty.clone();
        };
        let mut classes = self.classes_of(ty);
        classes.retain(|c| *c != class);
        if !classes.is_empty() {
            classes.insert(0, class);
            self.unite(&classes);
        }
        for f in ty.functions().iter().filter(|f| **f < BUILTIN) {
            self.reach((f - FUNCTION) as FuncId);
        }
        let mut out = ty.without(TABLE | FUNC);
        for (tag, stands) in [(TABLE, class as Obj), (FUNC, HOST)] {
            if ty.has(tag) {
                out.join(&Ty::obj(stands));
            }
        }
        out
    }

    /// Whether a place is the one for all the outside holds.
    pub(super) fn is_held(&self, loc: LocId) -> bool {
        let held = self.outside.as_ref().map(|outside| outside.held);
        self.open && held == Some(loc)
    }

    /// Whether another program runs this one.
    pub(super) fn is_hosted(&self) -> bool {
        match &self.strangers {
            Some(strangers) => strangers.hosted,
            None => self.outside.is_some(),
        }
    }

    /// Whether a class stands for the host's tables.
    pub fn is_outside(&self, c: ClassId) -> bool {
        self.outside
            .as_ref()
            .is_some_and(|outside| outside.class == c)
    }

    /// The chunks a host loads: those it was said to, and what the program asks it for.
    pub fn loadable(&self) -> Vec<FuncId> {
        let Some(outside) = &self.outside else {
            return Vec::new();
        };
        let files = self.files.values().flatten().map(|(_, file)| file);
        let mut all: Vec<FuncId> = outside
            .chunks
            .iter()
            .map(|(f, _)| f)
            .chain(self.modules.values())
            .chain(files)
            .copied()
            .collect();
        all.sort_unstable();
        all.dedup();
        all
    }

    /// Whether a function is a chunk that must have globals of its own: its host runs it so, and the program never runs it
    /// with the program's.
    pub fn has_own_globals(&self, f: FuncId) -> bool {
        let environments = self.classes_of(&self.locs[self.infos[f].env].ty);
        let shares = environments.contains(&self.class(GLOBALS));
        let own = self.outside.as_ref().is_some_and(|outside| {
            outside
                .chunks
                .iter()
                .any(|(chunk, own)| *chunk == f && own.is_some())
        });
        own && !shares
    }

    /// The functions a host may call: those it holds, and the chunks it loads.
    pub fn exported(&self) -> Vec<bool> {
        let mut exported = vec![self.open; self.hir.funcs.len()];
        if let Some(outside) = &self.outside {
            let held = &self.locs[outside.held].ty;
            held.functions()
                .iter()
                .filter(|f| **f < BUILTIN)
                .for_each(|f| exported[(f - FUNCTION) as FuncId] = true);
        }
        self.loadable().into_iter().for_each(|f| exported[f] = true);
        exported
    }

    /// Whether a global is the host's to set.
    pub fn is_given(&self, name: &[u8]) -> bool {
        self.outside.as_ref().is_some_and(|outside| {
            outside
                .host
                .gives
                .iter()
                .any(|(given, _)| given.as_bytes() == name)
        })
    }

    /// What is there before the program runs.
    pub(super) fn seed_host(&mut self) {
        let Some(outside) = self.outside.take() else {
            return;
        };
        let tables = Ty::obj(outside.class as Obj);
        let anybody = self.open || self.strangers.is_some();
        let threads = if anybody { ty::THREAD } else { 0 };
        let any = Ty::tags(NIL | ty::BOOL | NUM | STR | ty::USER | threads)
            .or(&tables)
            .or(&Ty::obj(HOST));
        for place in [outside.held, outside.given, self.classes[outside.class].all] {
            self.join(place, &any);
        }
        self.join(self.classes[outside.class].keys, &any.without(NIL));
        self.join(
            self.classes[outside.class].meta,
            &tables.clone().or(&Ty::NIL),
        );
        if self
            .strangers
            .as_ref()
            .is_none_or(|strangers| strangers.hosted)
        {
            self.join(self.classes[0].meta, &tables);
        }
        if self.open {
            // It may have changed whatever was there.
            self.outside = Some(outside);
            return;
        }
        for (_, globals) in &outside.chunks {
            if let Some(globals) = globals {
                self.join(
                    self.classes[*globals].meta,
                    &Ty::obj(outside.fallback as Obj),
                );
            }
        }
        self.seed(outside.fallback, "__index", &Ty::obj(GLOBALS as Obj));
        for (i, (path, given)) in outside.host.gives.iter().enumerate() {
            let (table, name) = match path.split_once('.') {
                Some((library, name)) => (lib::library(library).map_or(0, Value::at), name),
                None => (GLOBALS, &path[..]),
            };
            let ty = match given {
                Given::Anything => any.clone(),
                Given::Number(n) => Ty::num(Num::of(*n)),
                Given::Constant(text) => Ty::string(text),
                Given::Function => Ty::obj(HOST),
                Given::Nothing => Ty::NIL,
                Given::Text(_) | Given::Require | Given::DoFile => Ty::obj(HOST + 1 + i as Obj),
                Given::Library(library, name) => Ty::obj(builtin(library, name)),
            };
            let loc = self.field(table, &Name::from(name.as_bytes()));
            self.locs[loc].ty = Ty::BOTTOM;
            self.seed(table, name, &ty);
        }
        self.outside = Some(outside);
    }

    /// What is known of a host's function.
    pub fn host_function(&self, function: Obj) -> Option<&Given> {
        let at = function.checked_sub(HOST + 1)? as usize;
        self.outside
            .as_ref()?
            .host
            .gives
            .get(at)
            .map(|(_, given)| given)
    }

    pub(super) fn call_host(&mut self, function: Obj, args: &Many, site: usize) -> Many {
        match self.host_function(function).filter(|_| !self.open) {
            Some(Given::Text(text)) => return Many::one(Ty::string(text)),
            Some(Given::Require) => {
                let mut result = Ty::BOTTOM;
                for name in self.chunk_names(site, &args.get(0), "require of a module") {
                    result.join(&self.required(&name, site, true));
                }
                return Many::one(result);
            }
            Some(Given::DoFile) => return self.load_files((site, site), "dofile", &args.get(0)),
            _ => {}
        }
        if self.strangers.is_some() {
            return self.call_stranger(args, site);
        }
        let Some((held, given)) = self
            .outside
            .as_ref()
            .map(|outside| (outside.held, outside.given))
        else {
            return Many::none();
        };
        for ty in args.vals.iter().chain(&args.rest) {
            self.join(held, ty);
        }
        if self.open {
            self.yields.insert(site);
            self.collects.insert(site);
        }
        Many::any(self.read(given))
    }

    /// Whether the host may give the program the table of its globals: only when the program gave it that.
    pub fn gives_globals(&self) -> bool {
        self.outside.as_ref().is_some_and(|outside| {
            let given = &self.locs[outside.given].ty;
            self.open || self.classes_of(given).contains(&GLOBALS)
        })
    }

    /// What a host may do with all it holds: call every function with anything, read every table and list its keys.
    pub(super) fn walk_host(&mut self) {
        let Some(outside) = &self.outside else {
            return;
        };
        let (held, given, class) = (outside.held, outside.given, outside.class);
        let (chunks, takes) = (outside.chunks.clone(), outside.host.takes.clone());
        if self.strangers.is_some() {
            return self.let_strangers_call(&chunks, &takes);
        }
        self.loops += 1;
        if self.open {
            // Every function there is, whoever made it; a coroutine may begin with it, too.
            let given = Many::any(self.read(given));
            for f in 0..self.infos.len() {
                if self.infos[f].reached && f != self.anyone {
                    self.bodies.insert(f);
                    let results = self.call_function(f, &given, usize::MAX, true);
                    let results = results.unwrap_or_default();
                    for ty in results.vals.iter().chain(&results.rest) {
                        self.join(held, ty);
                    }
                }
            }
            for f in chunks
                .iter()
                .map(|(f, _)| *f)
                .filter(|f| !self.infos[*f].reached)
                .collect::<Vec<_>>()
            {
                self.reach(f);
            }
            self.loops -= 1;
            return;
        }
        for (f, globals) in &chunks {
            let globals = globals.unwrap_or(GLOBALS);
            self.join(self.infos[*f].env, &Ty::obj(globals as Obj));
            self.join(held, &Ty::obj(FUNCTION + *f as Obj));
        }
        let globals = chunks.iter().filter_map(|(_, globals)| *globals);
        let globals: Vec<ClassId> = globals.chain([GLOBALS]).collect();
        for name in &takes {
            for &table in &globals {
                let loc = self.field(table, &Name::from(name.as_bytes()));
                let ty = self.read(loc);
                self.join(held, &ty);
            }
        }
        let all = self.read(held).or(&self.read(self.classes[class].all));
        self.join(held, &all);
        let given = Many::any(self.read(given));
        for f in all.functions().iter().filter(|f| **f < BUILTIN) {
            let results = self
                .call_function((f - FUNCTION) as FuncId, &given, usize::MAX, true)
                .unwrap_or_default();
            for ty in results.vals.iter().chain(&results.rest) {
                self.join(held, ty);
            }
        }
        for c in self.classes_of(&all.keep(TABLE | FUNC)) {
            if c != class {
                self.classes[c].listed = true;
                for loc in [self.classes[c].elem, self.classes[c].all] {
                    let ty = self.read(loc);
                    self.join(held, &ty);
                }
            }
        }
        self.loops -= 1;
    }
}
