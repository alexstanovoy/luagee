//! The world around a program that another program runs.
//!
//! A host can give any value, may call or inspect anything it is given, and may mutate any non-fixed table it can reach
//! (including tables reached through fields or metatables). Fixed library tables are left untouched unless the host
//! declares entries in [`Host::gives`]; in particular, writes to the metatable of strings or to the `string` library
//! are only modeled when [`Host::changes_strings`] is enabled, because treating every `string` method as mutable
//! prevents constant-folding and specialization across all string calls. One place stands for all the host holds, and
//! one class for all tables of its own, whose fields are one place too. What it takes from the program by name (its
//! hooks, its chunks) is given to it from the start; everything else a function or a table must be handed over for.
//!
//! A program that loads code nobody knows yet is in a world of the same kind, but an open one: such code has the
//! globals, the library and through `debug.getinfo` every function, and may do with all of that what any code may. So
//! what gets there is no longer told apart: each table that does joins the one class, and each function is one that
//! anybody calls with anything, in any environment. What never gets there is known as well as in any other program.

use super::super::Source;
use super::super::hir::{FuncId, Name};
use super::super::set::Set;
use super::super::ty::{self, BUILTIN, FUNC, FUNCTION, HOST, NIL, NUM, Num, Obj, STR, TABLE, Ty};
use super::builtins::{builtin, is_level, is_loader};
use super::replay::Mark;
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
    /// It writes to the metatable of strings or to the `string` library it leads to. Every string method is then looked
    /// up when it is called.
    pub changes_strings: bool,
    /// How large its sources may be, and how many variables their functions may capture.
    pub limits: luagee_core::Limits,
}

/// A host's places in the analysis.
pub struct Outside {
    host: Host,
    /// Everything it may hold, and what it gives of that.
    held: LocId,
    given: LocId,
    /// All tables of its own.
    pub class: ClassId,
    /// Host-reachable tables and return values written into the string metatable or `string` library.
    pub string_class: ClassId,
    pub string_meta_class: ClassId,
    string_given: LocId,
    string_host: Obj,
    /// The chunks it loads, and the class of the globals each runs with when they are its own.
    pub chunks: Vec<(FuncId, Option<ClassId>)>,
    /// The metatable of such globals: what is not among them is looked for in the program's.
    fallback: ClassId,
}

impl Outside {
    /// What the host has before the program runs, by the table that is in and its name there.
    pub fn gives(&self) -> impl Iterator<Item = ((ClassId, &str), &Given)> {
        self.host.gives.iter().map(|(path, given)| {
            let place = match path.split_once('.') {
                Some((library, name)) => (lib::library(library).map_or(0, Value::at), name),
                None => (GLOBALS, &path[..]),
            };
            (place, given)
        })
    }

    /// The places that are its own: some may be one and the same.
    #[cfg(test)]
    pub(super) fn places(&self) -> [LocId; 3] {
        [self.held, self.given, self.string_given]
    }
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
        let string_class = self.new_class(None);
        let string_meta_class = self.new_class(None);
        let fallback = self.new_class(None);
        let places = &mut self.classes[class];
        (places.elem, places.named, places.other, places.all) = (fields, fields, fields, fields);
        (places.listed, places.dynamic, places.computed, places.bare) = (true, true, true, true);
        let string_given = self.new_loc();
        let string_host = HOST + 1 + host.gives.len() as Obj;
        let string_places = &mut self.classes[string_class];
        (
            string_places.listed,
            string_places.dynamic,
            string_places.computed,
            string_places.bare,
        ) = (true, true, true, true);
        let meta_places = &mut self.classes[string_meta_class];
        (meta_places.listed, meta_places.bare) = (true, true);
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
            string_class,
            string_meta_class,
            string_given,
            string_host,
            chunks: own,
            fallback,
        });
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
        self.outside.as_ref().is_some_and(|outside| {
            outside.class == c || outside.string_class == c || outside.string_meta_class == c
        })
    }

    /// Plain host-created classes (`own_globals` environments and their fallback metatable) that the
    /// runtime may adopt fresh tables into after validating all watched class invariants.
    pub fn adoptable_classes(&self) -> Vec<ClassId> {
        let Some(outside) = &self.outside else {
            return Vec::new();
        };
        let mut classes: Vec<ClassId> = outside
            .chunks
            .iter()
            .filter_map(|(_, globals)| *globals)
            .chain([outside.fallback])
            .collect();
        classes.sort_unstable();
        classes.dedup();
        classes
    }

    /// Allows `own_globals` environments that never depended on their fallback metatable to omit it at runtime.
    pub(super) fn relax_own_globals_meta(&mut self) {
        let Some(outside) = &self.outside else {
            return;
        };
        let fallback = self.class(outside.fallback);
        let fallback_mutated = self.classes[fallback]
            .fields
            .iter()
            .any(|(name, loc)| &name[..] != b"__index" && !self.locs[*loc].ty.is_bottom());
        if self.is_strange(fallback) || self.classes[fallback].dynamic || fallback_mutated {
            return;
        }
        let fallback_ty = Ty::obj(fallback as Obj);
        let own_classes: Vec<ClassId> = outside
            .chunks
            .iter()
            .filter_map(|(_, globals)| *globals)
            .collect();
        for g in own_classes {
            if self.class(g) != g || self.is_strange(g) {
                continue;
            }
            let class = &self.classes[g];
            if !class.needs_meta && self.locs[class.meta].ty == fallback_ty {
                self.classes[g].bare = true;
            }
        }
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
        let mut exported = vec![self.loads_more(); self.hir.funcs.len()];
        if let Some(outside) = &self.outside {
            let held = &self.locs[outside.held].ty;
            held.each_function()
                .take_while(|f| *f < BUILTIN)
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
        let threads = if self.loads_more() { ty::THREAD } else { 0 };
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
        for (_, globals) in &outside.chunks {
            if let Some(globals) = globals {
                self.join(
                    self.classes[*globals].meta,
                    &Ty::obj(outside.fallback as Obj),
                );
            }
        }
        self.seed(outside.fallback, "__index", &Ty::obj(GLOBALS as Obj));
        for (i, ((table, name), given)) in outside.gives().enumerate() {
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

    /// The number of what the host says that one of its functions does: the same for all that do the same. None if it
    /// says nothing.
    pub fn promise(&self, function: Obj) -> Option<usize> {
        let own = self.host_function(function)?;
        let gives = &self.outside.as_ref()?.host.gives;
        let same = || gives.iter().position(|(_, given)| given == own);
        match own {
            Given::Text(_) | Given::Require | Given::DoFile => same(),
            _ => None,
        }
    }

    pub(super) fn call_host(&mut self, function: Obj, args: &Many, site: usize) -> Many {
        // Whatever it does itself, finalizers may run before that, and those may be anybody's.
        self.touch(site);
        self.raise();
        match self.host_function(function) {
            Some(Given::Text(text)) => return Many::one(Ty::string(text)),
            Some(Given::Require) => {
                let mut result = Ty::BOTTOM;
                for name in self.chunk_names(site, &args.get(0), "require of a module") {
                    result.join(&self.required(&name, site, (true, false)));
                }
                return Many::one(result);
            }
            Some(Given::DoFile) => return self.load_files((site, site), "dofile", &args.get(0)),
            _ => {}
        }
        if self.strangers.is_some() {
            return self.call_stranger(args, site);
        }
        if let Some(outside) = &self.outside
            && function == outside.string_host
        {
            let (held, ret, string_class, string_meta_class) = (
                outside.held,
                outside.string_given,
                outside.string_class as Obj,
                outside.string_meta_class as Obj,
            );
            let (string_meta, string_lib) = (
                lib::STRING_META.at() as Obj,
                lib::library("string").map_or(0, Value::at) as Obj,
            );
            for ty in args.vals.iter().chain(&args.rest) {
                let mut escaped = ty
                    .without_obj(string_meta)
                    .without_obj(string_class)
                    .without_obj(string_meta_class);
                if string_lib != 0 {
                    escaped = escaped.without_obj(string_lib);
                }
                self.join(held, &escaped);
            }
            return Many::any(self.read(ret));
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
        Many::any(self.read(given))
    }

    /// Whether the host may give the program the table of its globals: only when the program gave it that.
    pub fn gives_globals(&self) -> bool {
        self.outside.as_ref().is_some_and(|outside| {
            let given = &self.locs[outside.given].ty;
            self.loads_more() || self.classes_of(given).contains(&GLOBALS)
        })
    }

    /// Whether the host may change the metatable of strings or the `string` library.
    pub fn changes_strings(&self) -> bool {
        self.loads_more()
            || self
                .outside
                .as_ref()
                .is_some_and(|outside| outside.host.changes_strings)
    }

    /// Names in the `string` library that the host declared in [`Host::gives`] (sorted, deduplicated).
    pub fn string_gives(&self) -> Vec<&[u8]> {
        let Some(outside) = &self.outside else {
            return Vec::new();
        };
        let mut names: Vec<&[u8]> = outside
            .host
            .gives
            .iter()
            .filter_map(|(path, _)| path.strip_prefix("string."))
            .map(str::as_bytes)
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// What a host may do with all it holds: call every function with anything, read every table and list its keys.
    pub(super) fn walk_host(&mut self) {
        let Some(outside) = &self.outside else {
            return;
        };
        let (
            held,
            given,
            class,
            string_class,
            string_meta_class,
            string_given,
            string_host,
            changes_strings,
        ) = (
            outside.held,
            outside.given,
            outside.class,
            outside.string_class,
            outside.string_meta_class,
            outside.string_given,
            outside.string_host,
            outside.host.changes_strings,
        );
        let (chunks, takes) = (outside.chunks.clone(), outside.host.takes.clone());
        if self.strangers.is_some() {
            return self.let_strangers_call(&chunks, &takes);
        }
        self.loops += 1;
        let mut chunk_funcs = Vec::with_capacity(chunks.len());
        for (f, globals) in &chunks {
            let globals = globals.unwrap_or(GLOBALS);
            self.join(self.infos[*f].env, &Ty::obj(globals as Obj));
            chunk_funcs.push(FUNCTION + *f as Obj);
        }
        self.join(held, &Ty::objs(chunk_funcs));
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
        for f in all.each_function().take_while(|f| *f < BUILTIN) {
            let results = self
                .call_function((f - FUNCTION) as FuncId, &given, usize::MAX, true)
                .unwrap_or_default();
            for ty in results.vals.iter().chain(&results.rest) {
                self.join(held, ty);
            }
        }
        let written = given.get(0);
        if all.has(ty::USER) {
            let meta = self.read(self.classes[0].meta);
            self.join(held, &meta);
        }
        if changes_strings {
            let string_meta = lib::STRING_META.at();
            let string_lib = lib::library("string").map_or(0, Value::at);
            let mut string_written = written.clone();
            if let Some(objs) = &written.objs {
                let mut changed = false;
                let mut saw_host_fn = false;
                let mut kept = Vec::with_capacity(objs.len());
                for o in objs.iter() {
                    if o >= FUNCTION && (is_level(o) || is_loader(o)) {
                        changed = true;
                    } else if o >= HOST {
                        changed = true;
                        saw_host_fn = true;
                    } else {
                        kept.push(o);
                    }
                }
                if saw_host_fn {
                    kept.push(string_host);
                }
                if changed {
                    string_written.objs = Set::of(kept);
                    if string_written.each_function().next().is_none() {
                        string_written.tags &= !FUNC;
                    } else {
                        string_written.tags |= FUNC;
                    }
                }
            }
            let string_meta_index = self.field(string_meta_class, &Name::from(&b"__index"[..]));
            let string_meta_handler = Ty::obj(string_class as Obj).or(&Ty::obj(string_host));
            self.join(string_meta_index, &string_meta_handler);
            self.join(self.classes[string_meta_class].all, &string_meta_handler);
            self.join(string_given, &string_written);
            for loc in [
                self.classes[string_class].elem,
                self.classes[string_class].named,
                self.classes[string_class].other,
                self.classes[string_class].all,
            ] {
                self.join(loc, &string_written);
            }
            self.join(
                self.classes[string_class].keys,
                &string_written.without(NIL),
            );
            self.join(
                self.classes[string_class].meta,
                &Ty::obj(string_meta_class as Obj).or(&Ty::NIL),
            );
            for c in [string_meta, string_lib] {
                if c == 0 {
                    continue;
                }
                for mark in [Mark::Listed, Mark::Dynamic, Mark::Computed, Mark::Bare] {
                    self.mark(c, mark);
                }
                for loc in [
                    self.classes[c].elem,
                    self.classes[c].named,
                    self.classes[c].other,
                    self.classes[c].all,
                ] {
                    self.join(loc, &string_written);
                }
                self.join(self.classes[c].keys, &string_written.without(NIL));
                let field_locs: Vec<LocId> =
                    self.classes[c].fields.iter().map(|(_, loc)| *loc).collect();
                for loc in field_locs {
                    self.join(loc, &string_written);
                }
                let given_locs: Vec<LocId> =
                    self.classes[c].given.values().map(|g| g.stored).collect();
                for loc in given_locs {
                    self.join(loc, &string_written);
                }
                self.join(
                    self.classes[c].meta,
                    &Ty::obj(string_meta_class as Obj).or(&Ty::NIL),
                );
            }
        }
        for c in self.classes_of(&all.keep(TABLE | FUNC)) {
            if c != class && c != string_class && c != string_meta_class {
                self.mark(c, Mark::Listed);
                for loc in [
                    self.classes[c].elem,
                    self.classes[c].all,
                    self.classes[c].meta,
                ] {
                    let ty = self.read(loc);
                    self.join(held, &ty);
                }
                if !self.classes[c].fixed {
                    for mark in [Mark::Dynamic, Mark::Computed, Mark::Bare] {
                        self.mark(c, mark);
                    }
                    for loc in [
                        self.classes[c].elem,
                        self.classes[c].named,
                        self.classes[c].other,
                        self.classes[c].all,
                    ] {
                        self.join(loc, &written);
                    }
                    self.join(self.classes[c].keys, &written.without(NIL));
                    let field_locs: Vec<LocId> =
                        self.classes[c].fields.iter().map(|(_, loc)| *loc).collect();
                    for loc in field_locs {
                        self.join(loc, &written);
                    }
                    let meta = written.keep(TABLE).or(&Ty::NIL);
                    self.join(self.classes[c].meta, &meta);
                }
            }
        }
        self.loops -= 1;
    }
}
