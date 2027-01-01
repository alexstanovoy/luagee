//! What the library's functions take and give: the tables they change, the functions they call.

use super::super::hir::{Expr, FuncId, Kind, Name};
use super::super::ty::{
    self, BUILTIN, FALSE, FUNC, FUNCTION, HOST, LISTED, NIL, NUM, Num, Obj, STR, TABLE, TRUE, Ty,
};
use std::rc::Rc;
use std::sync::LazyLock;

use super::super::Source;
use super::super::map::HashSet;
use super::host;
use super::replay::{Deed, Mark, Question, Rewrite, Visit, short};
use super::{Class, Failure, Flow, GLOBALS, Given, Many};
use crate::rt::{Value, lib};
use luagee_core::number;

/// A library function as an object of the analysis.
pub fn builtin(library: &str, name: &str) -> Obj {
    BUILTIN + lib::function(library, name).map_or(0, |f| f.at()) as Obj
}

const SIZE: f64 = 4_294_967_295.0;

/// How many names of files a program is compiled with that it may ask for, as far as their beginnings tell, and how much
/// text those have together. A folder may have any number of such files: the run loads the others, as it does all that
/// nobody knew of.
pub(super) const GUESSES: usize = 2048;
pub(super) const GUESSED_TEXT: usize = 4 << 20;

/// Global functions to which neither the length of a table nor the order of its keys shows.
const BLIND: [&str; 8] = [
    "assert",
    "getmetatable",
    "ipairs",
    "rawequal",
    "rawget",
    "rawset",
    "setmetatable",
    "type",
];

impl Flow<'_> {
    /// Makes the classes of the library's tables, whose numbers are those tables' indexes.
    pub(super) fn open_library(&mut self) {
        for _ in 0..lib::TABLES {
            let c = self.new_class(None);
            self.classes[c].once = true;
            self.classes[c].fixed = true;
        }
        self.seed_library();
    }

    pub(super) fn seed_library(&mut self) {
        let mut index = 1;
        for (i, (_, functions)) in lib::LIBRARIES.iter().enumerate() {
            for (name, _) in *functions {
                if i < lib::GLOBAL_LIBRARIES {
                    self.seed(i + 1, name, &Ty::obj(BUILTIN + index));
                }
                index += 1;
            }
        }
        for (i, (library, _)) in lib::LIBRARIES[..lib::GLOBAL_LIBRARIES].iter().enumerate() {
            self.seed(GLOBALS, library, &Ty::obj(i as Obj + 1));
            self.seed(lib::LOADED.at(), library, &Ty::obj(i as Obj + 1));
        }
        self.seed(
            GLOBALS,
            "_VERSION",
            &Ty::string(&Name::from(&b"Lua 5.1"[..])),
        );
        let math = lib::library("math").map_or(0, Value::at);
        self.seed(math, "pi", &Ty::num(Num::of(std::f64::consts::PI)));
        self.seed(math, "huge", &Ty::num(Num::of(f64::INFINITY)));
        let utf8 = lib::library("utf8").map_or(0, Value::at);
        self.seed(utf8, "charpattern", &Ty::STR);
        let package = lib::library("package").map_or(0, Value::at);
        self.seed(package, "loaded", &Ty::obj(lib::LOADED.at() as Obj));
        self.seed(package, "preload", &Ty::obj(lib::PRELOAD.at() as Obj));
        self.seed(package, "loaders", &Ty::obj(lib::LOADERS.at() as Obj));
        for &(name, _) in lib::PRELOAD_LOADERS {
            self.seed(lib::PRELOAD.at(), name, &Ty::obj(builtin("preload", name)));
        }
        for (i, (name, _)) in super::lib::buffer::FUNCTIONS.iter().enumerate() {
            let table = if i < 3 { lib::BUFFER } else { lib::BUFFER_META };
            let f = Ty::obj(builtin("string.buffer", name));
            self.seed(table.at(), name.trim_end(), &f);
            if *name == "tostring" {
                self.seed(table.at(), "__tostring", &f);
            }
        }
        self.seed(
            lib::BUFFER_META.at(),
            "__index",
            &Ty::obj(lib::BUFFER_META.at() as Obj),
        );
        if self.strangers.is_some() {
            self.seed(lib::BUFFER_META.at(), "__metatable", &Ty::STR);
        }
        let string = lib::library("string").map_or(0, Value::at);
        self.seed(lib::STRING_META.at(), "__index", &Ty::obj(string as Obj));
        self.seed_host();
    }

    /// A field a table has from the start.
    pub(super) fn seed(&mut self, c: usize, name: &str, ty: &Ty) {
        let name = Name::from(name.as_bytes());
        let loc = self.field(c, &name);
        self.join(loc, ty);
        self.join(self.classes[c].all, ty);
        if !self.classes[c].born.contains(&name) {
            Rc::make_mut(&mut self.classes[c].born).insert(name.clone());
        }
        let known = self.classes[c].given.get(&name).map(|given| given.stored);
        let stored = known.unwrap_or_else(|| self.new_loc());
        self.classes[c].given.insert(
            name,
            Given {
                first: ty.clone(),
                stored,
            },
        );
    }

    fn fresh(&mut self, site: usize) -> usize {
        let c = self.class_at(site);
        self.classes[c].foreign = true;
        self.class(c)
    }

    /// Calls whose meaning is in their place: the loaders, and what asks for the calling function.
    pub(super) fn special_call(
        &mut self,
        e: &Expr,
        f: &Ty,
        args: &[Expr],
        given: Many,
        tail: bool,
    ) -> Many {
        let told = given.clone();
        let walk = |flow: &mut Self| Some(flow.known_call(e, f, args, given, tail));
        let waits = f.keep(FUNC).sole() == Some(builtin("coroutine", "yield"));
        let result = match waits && !f.has(TABLE | ty::USER) {
            true => self.waiting_in_sight(walk),
            false => self.telling(f.sole(), &told, e.id, walk),
        };
        result.unwrap_or_default()
    }

    fn known_call(&mut self, e: &Expr, f: &Ty, args: &[Expr], given: Many, tail: bool) -> Many {
        if f.each_builtin().any(|f| is_loader(f) || is_level(f)) && self.is_vouched(e, args) {
            self.unreached.insert(e.id);
            return Many::one(Ty::BOTTOM);
        }
        // A loader that may be nil is still that loader, or an error.
        let only = f.each_function().next().filter(|_| f.count_objects() == 1);
        match only.and_then(|f| self.host_function(f)) {
            Some(host::Given::Require) => return self.require(e, args, &given),
            Some(host::Given::DoFile) => return self.load_file(e, "dofile", args, &given),
            _ => {}
        }
        let Some(function) = only.filter(|f| (BUILTIN..HOST).contains(f)) else {
            // `require` by value shows its names as well as any call does.
            let require = builtin("_G", "require");
            let loader = f.each_builtin().any(|f| is_loader(f) && f != require);
            if loader || (!given.get(0).has(FUNC) && f.each_builtin().any(is_level)) {
                let what = if loader {
                    "a loader"
                } else {
                    "getfenv or setfenv of a level"
                };
                let message = format!("{what} called through a value that may be another function");
                // What the program itself calls a loader is one.
                let spelled = self
                    .spelled(e)
                    .is_some_and(|name| LOADERS.iter().any(|loader| loader.as_bytes() == name));
                let certain = spelled && given.get(0).strings().is_none();
                self.report(e.id, &message, certain);
            }
            return self.call_tail(f, &given, e.id, false, tail);
        };
        let Some((library, name)) = lib::describe(Value::func(function - BUILTIN)) else {
            return Many::none();
        };
        match (library, name) {
            ("_G", "require") if self.may_find_otherwise() => {
                self.fail(e.id, "require with searchers of the program's own");
                Many::none()
            }
            ("_G", "require") => self.require(e, args, &given),
            ("_G", "load" | "loadstring") => self.load(e, args, &given),
            ("_G", "dofile" | "loadfile") => self.load_file(e, name, args, &given),
            ("_G", "module") if self.leave_to_the_run() => {
                // From here on the function's globals are in a table the run finds.
                let any = self.anything().unwrap_or_default().keep(TABLE);
                self.join(self.infos[self.cur].env, &any);
                Many::none()
            }
            ("_G", "module") => self.module(e, &given),
            ("_G", "setfenv") if !given.get(0).has(FUNC) => {
                let env = given.get(1).keep(TABLE);
                let mut found = Vec::new();
                for f in self.at_level(e, &given, "setfenv", tail) {
                    self.join(self.infos[f].env, &env);
                    self.infos[f].names_itself = true;
                    found.push(FUNCTION + f as Obj);
                }
                Many::one(Ty::objs(found))
            }
            ("_G", "getfenv") if !given.get(0).has(FUNC) => {
                if given.get(0).only(NUM) && given.get(0).num.constant() == Some(0.0) {
                    return Many::one(self.environment_of_chunks());
                }
                let mut env = Ty::BOTTOM;
                for f in self.at_level(e, &given, "getfenv", tail) {
                    self.infos[f].names_itself = true;
                    env.join(&self.read(self.infos[f].env));
                }
                Many::one(env)
            }
            // The function that asks for itself needs no record of the calls.
            ("debug", "getinfo")
                if given.get(0).num.constant() == Some(1.0) && given.get(0).only(NUM) =>
            {
                self.infos[self.cur].names_itself = true;
                let own = Ty::obj(FUNCTION + self.cur as Obj);
                self.call(f, &Many::one(own), e.id, false)
            }
            _ => self.call_tail(f, &given, e.id, false, tail),
        }
    }

    /// The expression numbered `site` asks for something only a run could tell.
    pub(super) fn fail(&mut self, site: usize, what: &str) {
        self.report(site, what, true);
    }

    /// It may ask for that, as far as the values that reach it are known.
    pub(super) fn doubt(&mut self, site: usize, what: &str) {
        self.report(site, what, false);
    }

    fn report(&mut self, site: usize, what: &str, certain: bool) {
        let failure = Failure {
            f: self.cur,
            site,
            what: what.to_owned(),
            certain,
        };
        if self.leave_to_the_run() {
            return;
        }
        // What reaches `anyone` is reported where it comes from.
        if self.cur != self.anyone {
            self.record(|_| Deed::Fail(Box::new(failure.clone())));
            self.failures.add(failure);
        }
    }

    /// Whether the program's author says that a call is never reached.
    fn is_vouched(&self, e: &Expr, args: &[Expr]) -> bool {
        let file = &self.hir.chunks[self.hir.funcs[self.cur].chunk].shown;
        let shown = args.first().map_or(e.line, |arg| arg.line);
        self.vouched
            .iter()
            .any(|(name, line)| name == file && (*line == e.line || *line == shown))
    }

    /// The name a call gives its function.
    fn spelled<'e>(&'e self, call: &'e Expr) -> Option<&'e [u8]> {
        let Kind::Call(callee, _) = &call.kind else {
            return None;
        };
        match &callee.kind {
            Kind::Global(name) => Some(name),
            Kind::Var(var) => Some(&self.hir.vars[*var].name),
            Kind::Index(_, key) => match &key.kind {
                Kind::Str(name) => Some(name),
                _ => None,
            },
            _ => None,
        }
    }

    /// The functions a level names: the one that asks, or those that call it.
    /// In tail position, the current frame is replaced before entering the builtin, so level 1 names the caller.
    fn at_level(&mut self, e: &Expr, given: &Many, what: &str, tail: bool) -> Vec<FuncId> {
        let mut level = given.get(0);
        if what == "getfenv" && level.has(NIL) {
            level = level.without(NIL).or(&Ty::num(Num::of(1.0)));
        }
        let level = level.num.constant().filter(|_| level.only(NUM));
        if !tail && level == Some(1.0) {
            return vec![self.cur];
        }
        if self.leave_to_the_run() {
            // Whoever calls it may be a stranger; the run knows by its record of the calls.
            self.traced = true;
            return Vec::new();
        }
        if !matches!(level, Some(1.0 | 2.0)) {
            self.fail(e.id, &format!("{what} of a level other than 0, 1 and 2"));
            return Vec::new();
        }
        self.go_unrecorded();
        let descending = self.descending;
        let info = &mut self.infos[self.cur];
        if !std::mem::replace(&mut info.asks_caller, true) {
            let src = if descending {
                &info.old_callers
            } else {
                &info.callers
            };
            info.asked = src.iter().map(|caller| caller.func).collect();
            // From now on each walk that calls this function tells it so: those before did not.
            self.turn();
        }
        let info = &self.infos[self.cur];
        let callers = if descending {
            &info.old_callers
        } else {
            &info.callers
        };
        if self.cur == 0
            || self.modules.values().any(|&module| module == self.cur)
            || info.asked.contains(&self.anyone)
            || callers.iter().any(|caller| !caller.direct)
        {
            self.fail(
                e.id,
                &format!(
                    "{what} of the calling function, which may be one of the library or the host"
                ),
            );
            return Vec::new();
        }
        if callers.iter().any(|caller| caller.tail) {
            self.fail(
                e.id,
                &format!("{what} of the calling function, reached through a tail call"),
            );
            return Vec::new();
        }
        if tail && level == Some(2.0) {
            self.fail(e.id, &format!("{what} of a level other than 0, 1 and 2"));
            return Vec::new();
        }
        self.infos[self.cur].asked.clone()
    }

    // --- loading --------------------------------------------------------------------------------------------

    /// The names of the modules or files a path can be: its own constants, or every one that begins as it does. A program
    /// that may load others is compiled with those that begin as some of its paths do: the run finds them by their names.
    pub(super) fn chunk_names(&mut self, site: usize, path: &Ty, what: &str) -> Vec<Name> {
        if let Some(names) = path.strings() {
            return names.to_vec();
        }
        let stems = match self.strangers {
            Some(_) => path.likely_stems(),
            None => path.stems(),
        };
        let stems = stems
            .filter(|stems| stems.iter().all(|stem| !stem.is_empty()))
            .unwrap_or_default()
            .to_vec();
        if !stems.is_empty() {
            // Whoever runs the program may have others that begin so.
            self.leave_to_the_run();
        }
        let mut names = Vec::new();
        for stem in &stems {
            let text = String::from_utf8_lossy(stem);
            let found = if what.starts_with("require") {
                self.resolver.modules(&text)
            } else {
                self.resolver.files(&text)
            };
            let is_module = what.starts_with("require");
            let found = found.map(|mut found| {
                let had_any = !found.is_empty();
                found.retain(|name| self.may_guess(name, is_module));
                (found, had_any)
            });
            match found {
                // As with a single name: a program may try a module it can do without.
                Some((_, false)) if is_module => {}
                Some((_, false)) => {
                    self.fail(site, &format!("{what}, none of which begins with '{text}'"))
                }
                Some((found, true)) => {
                    names.extend(found.iter().map(|name| Name::from(name.as_bytes())))
                }
                None => self.fail(site, &format!("{what} whose name is not a constant")),
            }
            if is_module {
                self.known_modules_starting_with(stem, &mut names);
            }
        }
        names.sort_unstable();
        names.dedup();
        if stems.is_empty() {
            self.fail(site, &format!("{what} whose name is not a constant"));
        }
        names
    }

    /// Known module names in `package.loaded`, `package.preload`, and the built-in libraries that begin with `stem`.
    fn known_modules_starting_with(&mut self, stem: &[u8], out: &mut Vec<Name>) {
        let mut collect_table = |flow: &mut Self, c: usize| {
            if flow.strangers.is_none() {
                // A field made later brings this function back. Where strangers put modules of their own there, no code is
                // to go by what all of them are: the last walks find such a field as well.
                flow.read(flow.classes[c].all);
            }
            for (name, loc) in flow.classes[c].fields.clone() {
                if name.starts_with(stem) && flow.ask(Question::Filled(short(loc))) {
                    out.push(name);
                }
            }
        };
        collect_table(self, lib::LOADED.at());
        let package = lib::library("package").map_or(0, Value::at);
        let preload = self.read_field(package, &Name::from(&b"preload"[..]));
        for c in self.classes_of(&preload) {
            collect_table(self, c);
        }
        for (library, _) in &lib::LIBRARIES[..lib::GLOBAL_LIBRARIES] {
            if library.as_bytes().starts_with(stem) {
                out.push(Name::from(library.as_bytes()));
            }
        }
    }

    /// Whether `package.loaders` may find a module elsewhere than where the compiler looks: only strangers' programs
    /// may change it.
    fn may_find_otherwise(&mut self) -> bool {
        if self.strangers.is_none() {
            return false;
        }
        let package = lib::library("package").map_or(0, Value::at);
        let loaders = self.read_field(package, &Name::from(&b"loaders"[..]));
        let searchers = self.read(self.classes[lib::LOADERS.at()].elem);
        !searchers.is_bottom() || loaders != Ty::obj(lib::LOADERS.at() as Obj)
    }

    fn require(&mut self, e: &Expr, args: &[Expr], given: &Many) -> Many {
        let path = given.get(0);
        let mut result = Ty::BOTTOM;
        if !path.is_bottom() {
            // Which of several modules it is, the library finds.
            let several = path.one_string().is_none();
            self.by_value |= several;
            for name in self.chunk_names(args.first().unwrap_or(e).id, &path, "require of a module")
            {
                result.join(&self.required(&name, e.id, (several, false)));
            }
        }
        Many::one(result)
    }

    /// Whether `package.preload` may hold an entry for `name`.
    pub fn has_preload(&self, name: &Name) -> bool {
        let package = lib::library("package").map_or(0, Value::at);
        let Some(preload_loc) = self.find_field(package, b"preload") else {
            return false;
        };
        let preload = &self.locs[preload_loc].ty;
        if preload.has(!TABLE) {
            return true;
        }
        self.classes_of(preload).into_iter().any(|c| {
            self.find_field(c, name)
                .is_some_and(|loc| !self.locs[loc].ty.is_bottom())
                || !self.locs[self.classes[c].named].ty.is_bottom()
                || self.is_strange(c)
        })
    }

    /// The value of a module, whose code is found and compiled. `by_value`: `require` itself was not in sight. `tried`:
    /// the program goes on without it.
    pub(super) fn required(
        &mut self,
        name: &Name,
        site: usize,
        (by_value, tried): (bool, bool),
    ) -> Ty {
        // What the program itself puts into `package.loaded` comes before all.
        let loading = builtin("", "loading");
        let loaded_raw = self.own_field(lib::LOADED.at(), name, site);
        let loaded = loaded_raw.without_obj(loading).when(true);
        if !loaded_raw.has(NIL | FALSE) && !loaded_raw.has_function(loading) {
            return loaded;
        }
        let mut result = loaded.clone();
        // A loader the program put into `package.preload` comes before any built-in or file module.
        let package = lib::library("package").map_or(0, Value::at);
        let preload = self.read_field(package, &Name::from(&b"preload"[..]));
        let preload_classes = self.classes_of(&preload);
        let mut preloaded = Ty::BOTTOM;
        for &c in &preload_classes {
            preloaded.join(&self.own_field(c, name, site));
        }
        if preload_classes.is_empty() || preload_classes.len() > 1 || preload.has(!TABLE) {
            preloaded.join(&Ty::NIL);
        }
        let builtin_loader = std::str::from_utf8(name)
            .ok()
            .and_then(|s| lib::function("preload", s))
            .map(|f| BUILTIN + f.at() as Obj);
        let only_builtin_preload =
            builtin_loader.is_some() && preloaded.only(FUNC) && preloaded.sole() == builtin_loader;
        let has_preload = preloaded.has(FUNC);
        if has_preload {
            if !only_builtin_preload || self.strangers.is_some() {
                self.note_loading(name);
            }
            let given = if only_builtin_preload {
                let sure = !by_value && !tried && loaded.is_bottom();
                self.preload_loader(&String::from_utf8_lossy(name), site, sure)
            } else {
                self.call(
                    &preloaded.keep(FUNC),
                    &Many::one(Ty::string(name)),
                    site,
                    true,
                )
            };
            result.join(&self.module_value(name, &given, site));
        }
        if !preloaded.is_bottom() && preloaded.only(FUNC) {
            return result;
        }
        if let Some(f) = self.modules.get(name).copied().or_else(|| {
            let source = self.resolver.module(&String::from_utf8_lossy(name))?;
            let f = self.chunk(site, &source)?;
            self.modules.insert(name.clone(), f);
            self.turn();
            Some(f)
        }) {
            self.note_loading(name);
            let mut others = self.modules.iter().filter(|(other, _)| *other != name);
            let is_file = self.files.values().flatten().any(|(_, file)| *file == f);
            self.note_repeats(f, is_file || others.any(|(_, module)| *module == f));
            // A host may give it the name in a form of its own.
            let hosted = self.is_hosted();
            let own = if hosted { Ty::STR } else { Ty::string(name) };
            let given = self.call_function(f, &Many::one(own), site, by_value || hosted);
            return result.or(&self.module_value(name, &given.unwrap_or_default(), site));
        }
        if tried {
            self.miss_module(site);
            return result;
        }
        // Whoever runs the program may find it.
        if self.leave_to_the_run() {
            return result;
        }
        if result.is_bottom() {
            // A program may try a module it can do without: that is an error at run time.
            if self.modules.remove(name).is_some() {
                self.turn();
            }
            return Ty::BOTTOM;
        }
        result
    }

    /// Notes that a chunk runs more than once, if it does.
    fn note_repeats(&mut self, f: FuncId, repeats: bool) {
        let info = &mut self.infos[f];
        let before = (info.repeats, info.once);
        info.repeats |= repeats;
        info.once &= !info.repeats;
        if before != (info.repeats, info.once) {
            self.turn();
        }
    }

    /// Notes that `load_module` stores the private `LOADING` sentinel in `package.loaded[name]` while loading.
    fn note_loading(&mut self, name: &Name) {
        let loading = Ty::obj(builtin("", "loading"));
        let loaded = lib::LOADED.at();
        let loc = self.field(loaded, name);
        self.join(loc, &loading);
        self.join(self.classes[loaded].all, &loading);
        if let Some(stored) = self.classes[loaded].given.get(name).map(|g| g.stored) {
            self.join(stored, &loading);
        }
        self.rewrite(loc, Rewrite::Written);
    }

    /// Models a call to one of the built-in lazy `package.preload` loaders (`string.buffer` or `table.*`).
    fn preload_loader(&mut self, name: &str, site: usize, sure: bool) -> Many {
        if name == "string.buffer" {
            let c = self.fresh(site);
            self.set_once(c, false);
            self.mark(c, Mark::Bare);
            for &(field, _) in &super::lib::buffer::FUNCTIONS[..3] {
                let f = Ty::obj(builtin("string.buffer", field));
                self.set_own(c, &Ty::string(&Name::from(field.as_bytes())), &f, site);
            }
            return Many::one(Ty::obj(c as Obj));
        }
        if let Some(extension) = name.strip_prefix("table.")
            && lib::function("table.*", extension).is_some()
        {
            let f = Ty::obj(builtin("table.*", extension));
            let table = self.class(lib::library("table").map_or(0, Value::at));
            let ext = Name::from(extension.as_bytes());
            if sure {
                self.set_own(table, &Ty::string(&ext), &f, site);
            } else {
                let loc = self.field(table, &ext);
                self.rewrite(loc, Rewrite::WrittenAt(short(site)));
                self.join(loc, &f);
                self.join(self.classes[table].all, &f);
                if let Some(stored) = self.classes[table].given.get(&ext).map(|g| g.stored) {
                    self.join(stored, &f);
                }
            }
            return Many::one(f);
        }
        Many::none()
    }

    /// Whether a closed-mode program can grow `c_depth` recursively enough for `pcall(require, ...)` to trap.
    fn has_c_reentry_for_require(&self) -> bool {
        let has_meta = self.classes.iter().any(|c| {
            c.dynamic
                || c.fields
                    .iter()
                    .any(|(n, _)| &n[..] == b"__tostring" || &n[..] == b"__gc")
        });
        if has_meta {
            return true;
        }
        self.locs.iter().any(|l| {
            l.ty.each_builtin().any(|f| {
                matches!(
                    f.checked_sub(BUILTIN)
                        .and_then(|i| lib::describe(Value::func(i))),
                    Some((
                        "_G",
                        "xpcall" | "load" | "loadstring" | "dofile" | "loadfile" | "module"
                    ))
                )
            })
        })
    }

    /// Whether `require(name)` is guaranteed to succeed without raising a Lua error (including preload/loaded
    /// mutations and C-stack overflow), allowing `pcall(require, name)` to keep `ok = true`.
    fn require_cannot_fail(&mut self, name: &Name, site: usize) -> bool {
        // It looks at everything there is.
        self.go_unrecorded();
        if self.strangers.is_some()
            || self.may_find_otherwise()
            || self.is_hosted()
            || !self.bodies.is_empty()
            || !self.infos[self.cur].once
            || self.has_c_reentry_for_require()
        {
            return false;
        }
        let loaded = lib::LOADED.at();
        if self.is_weak(loaded) || !self.locs[self.classes[loaded].named].ty.is_bottom() {
            return false;
        }
        let loading = builtin("", "loading");
        let loaded_raw = self.own_field(loaded, name, site);
        if loaded_raw.has_function(loading) {
            return false;
        }
        if !loaded_raw.is_bottom() && !loaded_raw.has(NIL | FALSE) {
            return true;
        }
        let Some(builtin_loader) = std::str::from_utf8(name)
            .ok()
            .and_then(|s| lib::function("preload", s))
            .map(|f| BUILTIN + f.at() as Obj)
        else {
            return false;
        };
        let package = lib::library("package").map_or(0, Value::at);
        let preload = self.read_field(package, &Name::from(&b"preload"[..]));
        if preload != Ty::obj(lib::PRELOAD.at() as Obj) {
            return false;
        }
        let preload_c = lib::PRELOAD.at();
        if self.is_weak(preload_c) || !self.locs[self.classes[preload_c].named].ty.is_bottom() {
            return false;
        }
        let preloaded = self.own_field(preload_c, name, site);
        preloaded.only(FUNC) && preloaded.sole() == Some(builtin_loader)
    }

    fn read_field(&mut self, c: usize, name: &Name) -> Ty {
        let loc = self.field(c, name);
        self.read(loc)
    }

    /// What `require` gives: the module's value, or what it left in `package.loaded`, or true.
    fn module_value(&mut self, name: &Name, given: &Many, site: usize) -> Ty {
        let loading = builtin("", "loading");
        let loc = self.field(lib::LOADED.at(), name);
        let stored_nil = self.strangers.is_some()
            || self.read(loc).has(NIL)
            || self.read(self.classes[lib::LOADED.at()].named).has(NIL);
        let loaded = self
            .own_field(lib::LOADED.at(), name, site)
            .without_obj(loading);
        let own = given.get(0);
        let mut value = own.without(NIL);
        if own.has(NIL) {
            if loaded.has(NIL | FALSE) {
                value.join(&Ty::tags(TRUE));
            }
            if loaded.has(FALSE) {
                value.join(&Ty::tags(FALSE));
            }
            if stored_nil {
                value.join(&Ty::NIL);
            }
        }
        self.join(loc, &value);
        self.join(self.classes[lib::LOADED.at()].all, &value);
        value.or(&loaded.when(true))
    }

    /// Compiles a chunk into the program.
    fn chunk(&mut self, site: usize, source: &Source) -> Option<FuncId> {
        let key = (Name::from(&source.name[..]), Name::from(&source.text[..]));
        let f = match self.sources.get(&key) {
            Some(known) => known.clone(),
            None => {
                let f = self.hir.add_chunk(&source.text, &source.name);
                self.adopt();
                self.sources.insert(key, f.clone());
                f
            }
        };
        match f {
            Ok(f) => {
                // Though its host may run it with others, here it has the program's globals.
                let globals = self.environment_of_chunks();
                self.join(self.infos[f].env, &globals);
                Some(f)
            }
            Err(message) => {
                self.fail(site, &format!("a file that does not compile: {message}"));
                None
            }
        }
    }

    /// `loadstring` or `load` of constant source: a function like any other, or nil and the message.
    fn load(&mut self, e: &Expr, args: &[Expr], given: &Many) -> Many {
        let source = given.get(0);
        if source.is_bottom() {
            return Many::one(Ty::BOTTOM);
        }
        let shown = args.first().unwrap_or(e);
        if !source.has(STR | NUM | FUNC) {
            // An error like any other wrong argument's.
            return Many::one(Ty::BOTTOM);
        }
        let Some(texts) = source_texts(&source) else {
            self.fail(shown.id, "source text that is not a constant");
            return self.known_sources(e.id);
        };
        let name = given.get(1);
        let mut results = Vec::new();
        for text in texts {
            let chunk = match name.one_string() {
                Some(name) => name.clone(),
                None if name.only(NIL) => text.clone(),
                None => {
                    self.fail(
                        args.get(1).unwrap_or(e).id,
                        "a chunk name that is not a constant",
                    );
                    return Many::one(Ty::BOTTOM);
                }
            };
            let key = (chunk.clone(), text.clone());
            let known = match self.sources.get(&key) {
                Some(known) => known.clone(),
                None => {
                    let f = self.hir.add_chunk(&text, &chunk);
                    self.adopt();
                    self.sources.insert(key, f.clone());
                    f
                }
            };
            results.push(match known {
                Ok(f) => {
                    let env = self.environment_of_chunks();
                    self.join(self.infos[f].env, &env);
                    self.note_known_source(e.id, f);
                    Many::one(Ty::obj(FUNCTION + f as Obj))
                }
                Err(message) => {
                    Many::list(vec![Ty::NIL, Ty::string(&Name::from(message.as_bytes()))])
                }
            });
        }
        Many::either(results)
    }

    fn load_file(&mut self, e: &Expr, what: &str, args: &[Expr], given: &Many) -> Many {
        self.load_files((e.id, args.first().unwrap_or(e).id), what, &given.get(0))
    }

    /// `dofile` or `loadfile` of the files a path can be; the path is shown as the expression numbered `shown`.
    pub(super) fn load_files(
        &mut self,
        (site, shown): (usize, usize),
        what: &str,
        path: &Ty,
    ) -> Many {
        if path.is_bottom() {
            return Many::one(Ty::BOTTOM);
        }
        let names = self.chunk_names(shown, path, &format!("{what} of a file"));
        let mut result: Option<Many> = None;
        for name in names {
            let Some(source) = self.resolver.file(&String::from_utf8_lossy(&name)) else {
                self.fail(
                    site,
                    &format!(
                        "{what} of a file that is not there: {}",
                        String::from_utf8_lossy(&name)
                    ),
                );
                continue;
            };
            let Some(f) = self.chunk(site, &source) else {
                continue;
            };
            let files = self.files.entry(site).or_default();
            if !files.contains(&(name.clone(), f)) {
                files.push((name.clone(), f));
                self.turn();
            }
            // The module `require` gives for the same file may run besides.
            let repeats = self.modules.values().any(|module| *module == f);
            self.note_repeats(f, repeats);
            let given = match what {
                "loadfile" => Some(Many::one(Ty::obj(FUNCTION + f as Obj))),
                _ => self.call_function(
                    f,
                    &Many::none(),
                    site,
                    self.is_hosted() || path.one_string().is_none(),
                ),
            };
            match (&mut result, given) {
                (Some(result), Some(given)) => result.join(&given),
                (None, given) => result = given,
                _ => {}
            }
        }
        let mut result = result.unwrap_or_else(|| Many::one(Ty::BOTTOM));
        if what == "loadfile" && path.one_string().is_none() {
            // The name may be none of theirs.
            result.join(&Many::list(vec![Ty::NIL, Ty::STR]));
        }
        result
    }

    /// `module(name, ...)`: the calling chunk's globals become the module's table.
    fn module(&mut self, e: &Expr, given: &Many) -> Many {
        // Without a name it is an error of the run; `module(...)` is given it by `require`.
        let name = given.get(0).keep(STR | NUM);
        if name.is_bottom() {
            return Many::none();
        }
        let Some(name) = name.one_string().cloned() else {
            self.fail(e.id, "module with a name that is not a constant");
            return Many::none();
        };
        // The table is what `package.loaded` has, or what is found at the name's path, or a new one.
        let loaded = self.field(lib::LOADED.at(), &name);
        let mut table = self.read(loaded).keep(TABLE);
        let mut parents = vec![GLOBALS];
        let mut path = name.split(|b| *b == b'.').peekable();
        while let Some(part) = path.next() {
            let part = Name::from(part);
            let mut next = Ty::BOTTOM;
            for parent in parents {
                let made = match (path.peek(), self.packages.get(&(parent, part.clone()))) {
                    (None, _) => self.fresh(e.id),
                    (_, Some(made)) => self.class(*made),
                    _ => self.new_class(None),
                };
                if self.packages.insert((parent, part.clone()), made) != Some(made) {
                    self.turn();
                }
                let found = self
                    .read_field(parent, &part)
                    .keep(TABLE)
                    .or(&Ty::obj(made as Obj));
                self.set_own(parent, &Ty::string(&part), &found, e.id);
                next.join(&found);
            }
            parents = self.classes_of(&next);
        }
        table.join(&Ty::objs(parents.into_iter().map(|c| c as Obj).collect()));
        self.set_own(lib::LOADED.at(), &Ty::string(&name), &table, e.id);
        self.get_field(&table, &Name::from(&b"_NAME"[..]), e.id);
        for (field, ty) in [
            ("_M", table.clone()),
            ("_NAME", Ty::string(&name)),
            ("_PACKAGE", Ty::STR),
        ] {
            self.set_key(
                &table,
                &Ty::string(&Name::from(field.as_bytes())),
                &ty,
                e.id,
            );
        }
        for class in self.classes_of(&table) {
            self.mark(class, Mark::Dynamic);
        }
        self.join(self.infos[self.cur].env, &table);
        for option in given.vals.iter().skip(1) {
            self.call(option, &Many::one(table.clone()), e.id, true);
        }
        Many::none()
    }

    // --- everything else ------------------------------------------------------------------------------------

    /// What a library function gives for its arguments; None when it cannot return.
    pub(super) fn builtin(&mut self, index: Obj, args: &Many, site: usize) -> Option<Many> {
        let (library, name) = lib::describe(Value::func(index))?;
        match (library, name) {
            ("_G", "collectgarbage") => {
                self.collects.insert(site);
                if may_collect(&args.get(0)) {
                    // The finalizers of strangers.
                    self.touch(site);
                    self.raise();
                }
            }
            ("coroutine", "resume") | ("", "wrap") => {
                self.collects.insert(site);
                self.disturb(site);
            }
            ("table", "move") | ("table.*", "clear") => {
                self.visit(Visit::Store, site);
            }
            _ => {}
        }
        if self.may_be_strange(&args.get(0)) && writes_unseen(library, name) {
            args.vals
                .iter()
                .skip(1)
                .chain(&args.rest)
                .for_each(|arg| self.hand_over(arg));
            self.touch(site);
        }
        if !(library == "_G" && BLIND.contains(&name)) {
            args.vals
                .iter()
                .chain(&args.rest)
                .for_each(|arg| self.measure(arg));
        }
        Some(match library {
            "_G" => return self.base(name, args, site),
            "string" => self.string(name, args, site),
            "table" | "table.*" => self.table_function(name, args, site),
            "preload" => self.preload_loader(name, site, false),
            "math" => Many::one(Ty::num(self.math(name, args)?)).with(name),
            "bit" if name == "tohex" => Many::one(Ty::STR),
            "bit" => Many::one(Ty::int(-2_147_483_648.0, 2_147_483_647.0)),
            "coroutine" => self.coroutine(name, args, site),
            "debug" if name == "getinfo" => {
                let mut func = args.get(0).keep(FUNC);
                if !args.get(0).only(FUNC) {
                    self.traced = true;
                    let running = match self.anything() {
                        Some(any) => any.keep(FUNC),
                        None => self.running(),
                    };
                    func.join(&running);
                }
                let c = self.fresh(site);
                for field in ["source", "short_src", "what"] {
                    self.set_own(
                        c,
                        &Ty::string(&Name::from(field.as_bytes())),
                        &Ty::STR,
                        site,
                    );
                }
                for field in ["linedefined", "lastlinedefined", "currentline"] {
                    self.set_own(
                        c,
                        &Ty::string(&Name::from(field.as_bytes())),
                        &Ty::int(-1.0, SIZE),
                        site,
                    );
                }
                self.set_own(c, &Ty::string(&Name::from(&b"func"[..])), &func, site);
                self.mark(c, Mark::Listed);
                Many::one(Ty::obj(c as Obj).or(&Ty::NIL))
            }
            "debug" => {
                self.traced = true;
                let first = args.get(0);
                let mut out = Ty::STR;
                if !first.only(ty::THREAD) && (!args.vals.is_empty() || args.rest.is_some()) {
                    out.join(&first);
                }
                if first.has(ty::THREAD) && (args.vals.len() > 1 || args.rest.is_some()) {
                    out.join(&args.get(1));
                }
                Many::one(out)
            }
            "utf8" => match name {
                "char" => Many::one(Ty::STR),
                "codes" => Many::list(vec![Ty::obj(builtin("", "codes_aux")), Ty::STR, Ty::NIL]),
                "len" => Many {
                    vals: vec![Ty::int(0.0, SIZE).or(&Ty::NIL), Ty::int(1.0, SIZE)],
                    min: 1,
                    rest: None,
                },
                "offset" => Many::one(Ty::int(0.0, SIZE).or(&Ty::NIL)),
                _ => Many::any(Ty::int(0.0, 1_114_111.0)),
            },
            "package" => {
                // The metatable is one the library makes, or the one there is.
                let index = Ty::string(&Name::from(&b"__index"[..]));
                let globals = self.environment_of_chunks();
                let created = match self.strangers.is_some() {
                    true => self.anything().unwrap_or_default().keep(TABLE),
                    false => {
                        let meta = self.fresh(site);
                        self.set_own(meta, &index, &globals, site);
                        Ty::obj(meta as Obj)
                    }
                };
                for c in self.classes_of(&args.get(0)) {
                    self.mark(c, Mark::Bare);
                    let metas = self.read(self.classes[c].meta);
                    for meta in self.classes_of(&metas) {
                        self.set_own(meta, &index, &globals, site);
                    }
                    self.join(self.classes[c].meta, &created);
                }
                Many::none()
            }
            "string.buffer" => self.buffer(name, args, site),
            _ => self.hidden(name, args, site),
        })
    }

    fn base(&mut self, name: &str, args: &Many, site: usize) -> Option<Many> {
        let first = args.get(0);
        Some(match name {
            "assert" => {
                let error = args.get(1);
                self.throw(&error.without(NIL));
                let mut given = args.clone();
                if let Some(ty) = given.vals.first_mut() {
                    *ty = ty.when(true);
                }
                given
            }
            "error" => {
                self.blames_callers |= is_level_from(&args.get(1), 2);
                // The caller of its caller may be past a protected call, where only a record of all calls finds it.
                self.traced |= is_level_from(&args.get(1), 3);
                self.throw(&first);
                if first.has(STR) {
                    self.join(self.thrown, &Ty::STR);
                }
                return None;
            }
            "collectgarbage" => Many::one(Ty::num(Num::ANY).or(&Ty::BOOL)),
            "gcinfo" => Many::one(Ty::int(0.0, SIZE)),
            "getfenv" | "setfenv" if is_level_of_a_call(name, &first) => {
                self.traced |= self.strangers.is_some();
                self.doubt(
                    site,
                    &format!("{name} of a level, called by another function"),
                );
                Many::none()
            }
            "getfenv" => {
                let valid_str = first.has(STR)
                    && first.strings().is_none_or(|texts| {
                        texts
                            .iter()
                            .any(|text| number::parse(text).is_some_and(f64::is_finite))
                    });
                if !first.has(FUNC | NIL | NUM) && !valid_str {
                    return None;
                }
                // Without a function it is about who calls it: that is this one, or one of the library.
                let own = self.environment();
                if first.has(NIL) && self.classes_of(&own).iter().any(|c| *c != GLOBALS) {
                    self.doubt(
                        site,
                        "getfenv of what may be nil, where the globals may be others",
                    );
                }
                let mut env = Ty::BOTTOM;
                if self.may_be_strange(&first) {
                    env = self.anything().unwrap_or_default().keep(TABLE);
                }
                for f in first.each_function().take_while(|f| *f < BUILTIN) {
                    env.join(&self.read(self.infos[(f - FUNCTION) as usize].env));
                }
                Many::one(env.or(&self.environment_of_chunks()))
            }
            "setfenv" => {
                let env = args.get(1).keep(TABLE);
                for f in first.each_function().take_while(|f| *f < BUILTIN) {
                    self.join(self.infos[(f - FUNCTION) as usize].env, &env);
                }
                Many::one(first.keep(FUNC))
            }
            "getmetatable" if self.may_be_strange(&first) => {
                Many::one(self.anything().unwrap_or_default())
            }
            "getmetatable" => {
                let mut shown = Ty::NIL;
                for owner in self.owners(&first) {
                    let metas = self.metas_of(owner);
                    shown.join(&metas);
                    for m in self.classes_of(&metas) {
                        let instead = self.own_field(m, &Name::from(&b"__metatable"[..]), site);
                        shown.join(&instead);
                    }
                }
                if first.has(ty::USER) {
                    // The string buffers' says what it is.
                    shown.join(&Ty::STR);
                }
                Many::one(shown)
            }
            "setmetatable" => {
                let meta = args.get(1).keep(TABLE | NIL);
                let born = self.births.contains(&site);
                for c in self.classes_of(&first) {
                    if self.is_strange(c) {
                        continue;
                    }
                    let direct = born || self.is_made_here(c, site);
                    if !direct || meta.has(NIL) {
                        self.mark(c, Mark::Bare);
                    }
                    let place = self.classes[c].meta;
                    self.write(place, &meta.keep(TABLE), site);
                    if meta.has(NIL) {
                        // Taking it away is a write as well.
                        self.rewrite(place, Rewrite::Any);
                    }
                }
                Many::one(first.keep(TABLE))
            }
            "newproxy" => {
                let meta = self.fresh(site);
                self.join(self.classes[0].meta, &Ty::obj(meta as Obj));
                self.set_once(meta, false);
                // From here on the collector may call the finalizer at any time.
                let user = Ty::tags(ty::USER);
                let finalizer = self.own_field(meta, &Name::from(&b"__gc"[..]), site);
                self.call(&finalizer, &Many::one(user.clone()), site, true);
                // Those of strangers that waited to be run are now.
                self.touch(site);
                self.raise();
                Many::one(user)
            }
            "print" => {
                for ty in args.vals.iter().chain(&args.rest) {
                    self.meta_call(&[ty], "__tostring", &[ty], site);
                }
                Many::none()
            }
            "tostring" => {
                let mut shown = Many::one(if first.one_string().is_some() {
                    first.clone()
                } else {
                    Ty::STR
                });
                if let Some(given) = self.meta_calls(&[&first], "__tostring", &[&first], site) {
                    shown.join(&given);
                }
                shown
            }
            "rawequal" => Many::one(Ty::BOOL),
            "rawget" => {
                let key = args.get(1);
                let mut ty = Ty::BOTTOM;
                for c in self.classes_of(&first) {
                    let own = match key.one_string() {
                        Some(name) => self.own_field(c, &name.clone(), site),
                        None => self.own_key(c, &key),
                    };
                    ty.join(&own);
                }
                Many::one(ty)
            }
            "rawset" => {
                for c in self.classes_of(&first) {
                    self.set_own(c, &args.get(1), &args.get(2), site);
                }
                Many::one(first.keep(TABLE))
            }
            "select" => {
                if first.one_string().is_some_and(|s| s.starts_with(b"#")) {
                    return Some(Many::one(Ty::int(0.0, LISTED)));
                }
                if let (Some(n), true) = (first.num.constant(), first.only(NUM))
                    && (1.0..=LISTED).contains(&n)
                {
                    return Some(args.skip(n as usize));
                }
                let mut all = Ty::BOTTOM;
                args.vals
                    .iter()
                    .skip(1)
                    .chain(&args.rest)
                    .for_each(|ty| _ = all.join(ty));
                if first.has(STR) {
                    all.join(&Ty::int(0.0, LISTED));
                }
                Many::any(all)
            }
            "tonumber" => {
                let mut ty = Ty::BOTTOM;
                let plain = args.exact() == Some(1);
                if first.has(NUM) {
                    ty.join(&if plain {
                        first.keep(NUM)
                    } else {
                        Ty::num(Num::ANY)
                    });
                }
                if !first.only(NUM) || !plain {
                    ty.join(&Ty::num(Num::ANY).or(&Ty::NIL));
                }
                Many::one(ty)
            }
            "type" => Many::one(self.type_names(&first)),
            "unpack" => {
                let mut ty = Ty::NIL;
                for c in self.classes_of(&first) {
                    ty.join(&self.read(self.classes[c].elem));
                }
                Many::any(ty)
            }
            "pcall" => {
                // The protected call is the first level, and the record of all calls knows the others.
                self.traced |= is_error_from_afar(&first, &args.get(2));
                let (mut given, theirs) = self.raising(|flow| {
                    flow.trying(&first, |flow| flow.call(&first, &args.skip(1), site, false))
                });
                if !theirs
                    && first.only(FUNC)
                    && first.sole() == Some(builtin("_G", "require"))
                    && args
                        .get(1)
                        .one_string()
                        .cloned()
                        .is_some_and(|name| self.require_cannot_fail(&name, site))
                {
                    given.vals.insert(0, Ty::bool(true));
                    given.min += 1;
                    return Some(given);
                }
                self.protected(given, true, theirs)
            }
            // Through `pcall`, or a value: a module that is missing is an error of the run.
            "require" if self.may_find_otherwise() => {
                self.fail(site, "require with searchers of the program's own");
                Many::none()
            }
            "require" => {
                let tried = self.is_tried();
                let mut result = Ty::BOTTOM;
                if first.has(STR | NUM) {
                    for name in
                        self.chunk_names(site, &first.keep(STR | NUM), "require of a module")
                    {
                        result.join(&self.required(&name, site, (true, tried)));
                    }
                }
                self.by_value = true;
                return (!result.is_bottom()).then(|| Many::one(result));
            }
            "load" | "loadstring" | "loadfile" | "dofile" | "module" => {
                // Anything else is an error like any other wrong argument's.
                if !first.has(STR | FUNC) {
                    return None;
                }
                self.doubt(
                    site,
                    &format!(
                        "{name} called by another function, which does not show what it loads"
                    ),
                );
                Many::none()
            }
            "xpcall" => {
                if self.strangers.is_some() && self.handler_needs_trace(&args.get(1)) {
                    self.traced = true;
                }
                self.traced |= is_error_from_afar(&first, &args.get(3));
                let error = self.read(self.thrown);
                let mut handled = self.call(&args.get(1), &Many::one(error), site, true);
                let (given, theirs) = self.raising(|flow| {
                    flow.trying(&first, |flow| flow.call(&first, &args.skip(2), site, false))
                });
                if theirs {
                    let error = self.caught(theirs);
                    handled.join(&self.call(&args.get(1), &Many::one(error), site, true));
                }
                let mut given = self.protected(given, false, theirs);
                // The handler's first value, or the words for an error in it.
                let failed = handled.get(0).or(&Ty::STR);
                given.vals[1].join(&failed);
                self.outcome = self.outcome.take().map(|(given, _)| (given, failed));
                given
            }
            "next" => {
                let (key, value) = self.list(&first);
                let ends = if key.is_bottom() { Ty::BOTTOM } else { value };
                Many {
                    vals: vec![key.or(&Ty::NIL), ends],
                    min: 1,
                    rest: None,
                }
            }
            "pairs" => Many::list(vec![
                Ty::obj(builtin("_G", "next")),
                first.keep(TABLE),
                Ty::NIL,
            ]),
            "ipairs" => Many::list(vec![
                Ty::obj(builtin("", "ipairs_aux")),
                first.keep(TABLE),
                Ty::int(0.0, 0.0),
            ]),
            _ => Many::none(),
        })
    }

    /// `pcall`'s results: true and the call's, or false and the error.
    fn protected(&mut self, given: Many, raised: bool, theirs: bool) -> Many {
        let error = self.caught(theirs);
        self.outcome = Some((given.clone(), error.clone()));
        // What never returns only ever fails.
        let mut vals = vec![if given.diverges() {
            Ty::bool(false)
        } else {
            Ty::BOOL
        }];
        let min = (given.min + 1).min(2);
        vals.extend(given.vals);
        if vals.len() < 2 {
            vals.push(given.rest.clone().unwrap_or_default());
        }
        if raised {
            vals[1].join(&error);
        }
        Many {
            vals,
            min,
            rest: given.rest,
        }
    }

    /// Whether a compiled `xpcall` handler in open mode may inspect call-stack frames or trigger dynamic code.
    fn handler_needs_trace(&self, handler: &Ty) -> bool {
        let callable = handler.keep(FUNC);
        if callable.is_bottom() {
            return false;
        }
        if self.may_be_strange(&callable) || callable.each_function().next().is_none() {
            return true;
        }
        callable.each_function().any(|f| {
            if f >= super::HOST {
                true
            } else if let Some(idx) = f.checked_sub(BUILTIN) {
                !lib::is_frame_blind(Value::func(idx))
            } else {
                !hir_is_frame_blind(&self.hir.funcs[(f - FUNCTION) as usize])
            }
        })
    }

    /// Whether a class's tables are made by an argument of the call at `site`.
    fn is_made_here(&self, c: usize, site: usize) -> bool {
        // The constructor is the call's first argument when its number falls between the callee's and the call's.
        let Class { ctor, .. } = &self.classes[c];
        ctor.is_some_and(|ctor| self.first_args.get(&site) == Some(&ctor))
    }

    fn type_names(&self, ty: &Ty) -> Ty {
        let kinds = [
            (NIL, "nil"),
            (ty::BOOL, "boolean"),
            (NUM, "number"),
            (STR, "string"),
            (TABLE, "table"),
            (FUNC, "function"),
            (ty::USER, "userdata"),
            (ty::THREAD, "thread"),
        ];
        let mut names = Ty::BOTTOM;
        for (tags, name) in kinds {
            if ty.has(tags) {
                names.join(&Ty::string(&Name::from(name.as_bytes())));
            }
        }
        names
    }

    /// What a function of `string` gives for constants, as the interpreter answers it.
    fn evaluate(&mut self, name: &str, args: &Many) -> Option<Many> {
        const PURE: [&str; 8] = [
            "format", "gsub", "lower", "match", "rep", "reverse", "sub", "upper",
        ];
        if !PURE.contains(&name) || args.exact()? == 0 {
            return None;
        }
        // A call without the text itself fails, and gives nothing.
        let mut args = args.vals.clone();
        args[0] = args[0].without(NIL);
        if args[0].is_bottom() {
            return Some(Many::one(Ty::BOTTOM));
        }
        let constant = |ty: &Ty| {
            ty.one_string().is_some()
                || ty.only(NIL)
                || (ty.only(NUM) && ty.num.constant().is_some())
        };
        if !args.iter().all(constant) {
            return None;
        }
        // `%p` exposes VM-specific heap object identity, which differs between `EVAL_PROGRAM` and the compiled VM.
        if name == "format"
            && args[0]
                .one_string()
                .is_some_and(|fmt| format_uses_pointer(fmt))
        {
            return None;
        }
        let limits = luagee_core::Limits::DEFAULT
            .with_fuel_per_call(1 << 16)
            .with_memory(1 << 22);
        let mut lua = luagee_aot_rt::host::Lua::open(
            &luagee_aot_rt::rt::EVAL_PROGRAM,
            limits,
            luagee_core::Keys {
                hash: [0, 0],
                random: 0,
            },
        );
        let mut given = Vec::new();
        for ty in &args {
            given.push(match (ty.one_string(), ty.num.constant()) {
                (Some(text), _) => lua.string(text).ok()?,
                (None, Some(n)) => luagee_aot_rt::host::Value::Number(n),
                _ => luagee_aot_rt::host::Value::Nil,
            });
        }
        let luagee_aot_rt::host::Value::Table(library) = lua.global("string").ok()? else {
            return None;
        };
        let function = lua.vm().raw_get_field(library, name.as_bytes()).ok()?;
        let results = lua.call(function, &given).ok()?;
        let known = |value: &luagee_aot_rt::host::Value| match value {
            luagee_aot_rt::host::Value::Number(n) => Some(Ty::num(Num::of(*n))),
            luagee_aot_rt::host::Value::Nil => Some(Ty::NIL),
            _ => lua
                .bytes(*value)
                .filter(|text| text.len() <= 1 << 12)
                .map(|text| Ty::string(&text.into())),
        };
        Some(Many::list(
            results.iter().map(known).collect::<Option<_>>()?,
        ))
    }

    fn string(&mut self, name: &str, args: &Many, site: usize) -> Many {
        if let Some(known) = self.evaluate(name, args) {
            return known;
        }
        let position = || Ty::int(1.0, SIZE).or(&Ty::NIL);
        match name {
            "byte" => {
                let byte = Ty::int(0.0, 255.0);
                match args.exact() {
                    Some(1 | 2) => Many {
                        vals: vec![byte],
                        min: 0,
                        rest: None,
                    },
                    _ => Many::any(byte),
                }
            }
            "len" => Many::one(Ty::int(0.0, SIZE)),
            "find" => {
                let plain_arg = !args.get(3).has(NIL | FALSE) && !args.get(3).is_bottom();
                let captures = if plain_arg {
                    Some(0)
                } else {
                    args.get(1)
                        .one_string()
                        .and_then(|p| captures(p, true))
                        .map(|all| all.len())
                };
                let vals = vec![position(), Ty::int(0.0, SIZE)];
                let capture = Ty::STR.or(&Ty::int(1.0, SIZE));
                Many {
                    vals: vals
                        .into_iter()
                        .chain((0..captures.unwrap_or(0)).map(|_| capture.clone()))
                        .collect(),
                    min: 1,
                    rest: captures.is_none().then_some(capture),
                }
            }
            "match" => {
                let capture = Ty::STR.or(&Ty::int(1.0, SIZE)).or(&Ty::NIL);
                match args.get(1).one_string().and_then(|p| captures(p, true)) {
                    // Position captures are the only ones that are numbers.
                    Some(all) => {
                        let one = if all.contains(&true) {
                            capture
                        } else {
                            Ty::STR.or(&Ty::NIL)
                        };
                        Many {
                            vals: vec![one; all.len().max(1)],
                            min: 1,
                            rest: None,
                        }
                    }
                    None => Many {
                        vals: vec![capture.clone()],
                        min: 1,
                        rest: Some(capture),
                    },
                }
            }
            "gmatch" => {
                let one = args
                    .get(1)
                    .one_string()
                    .and_then(|p| captures(p, false))
                    .map(|all| (all.len().max(1), all.contains(&true)));
                self.join(self.classes[0].keys, &Ty::STR);
                self.note_matches(site, one);
                Many::one(Ty::obj(builtin("", "gmatch_aux")))
            }
            "gsub" => {
                let by = args.get(2);
                let capture = Ty::STR.or(&Ty::int(1.0, SIZE));
                if by.has(FUNC) {
                    let known = args.get(1).one_string().and_then(|p| captures(p, true));
                    let count = known.as_ref().map(|all| all.len().max(1));
                    let one = match &known {
                        Some(all) if !all.contains(&true) => Ty::STR,
                        _ => capture.clone(),
                    };
                    let given = match count {
                        Some(n) => Many::list(vec![one; n]),
                        None => Many {
                            vals: vec![capture.clone()],
                            min: 1,
                            rest: Some(capture.clone()),
                        },
                    };
                    self.call(&by.keep(FUNC), &given, site, true);
                }
                if by.has(TABLE) {
                    self.get_key(&by.keep(TABLE), &capture, site);
                }
                Many::list(vec![Ty::STR, Ty::int(0.0, SIZE)])
            }
            "format" => {
                for ty in args.vals.iter().chain(&args.rest) {
                    self.meta_call(&[ty], "__tostring", &[ty], site);
                }
                Many::one(Ty::STR)
            }
            _ => Many::one(Ty::STR),
        }
    }

    /// Notes what a `gmatch` finds: not known, if it is not always the same.
    fn note_matches(&mut self, site: usize, found: Option<(usize, bool)>) {
        let before = self.matches.get(&site).copied();
        let known = found.filter(|_| before.is_none_or(|before| before == found));
        if before != Some(known) {
            self.matches.insert(site, known);
            self.turn();
        }
    }

    /// Where `table.insert` stores something: behind the last item, or at any integer it is given.
    fn position_of_item(&self, args: &Many) -> Ty {
        if args.exact() == Some(2) {
            return Ty::int(1.0, SIZE);
        }
        let given = args.get(1);
        if given.only(NUM) && !given.num.nan && given.num.most() <= ty::EXACT {
            return Ty::int(
                given.num.lo.trunc().min(1.0),
                given.num.hi.trunc().max(SIZE),
            );
        }
        Ty::int(f64::NEG_INFINITY, f64::INFINITY)
    }

    fn table_function(&mut self, name: &str, args: &Many, site: usize) -> Many {
        let t = args.get(0).keep(TABLE);
        let classes = self.classes_of(&t);
        let int = Ty::int(0.0, SIZE);
        match name {
            "concat" => Many::one(Ty::STR),
            "getn" | "nkeys" => {
                if name == "nkeys" {
                    self.list(&t);
                }
                Many::one(int)
            }
            "maxn" => {
                self.list(&t);
                Many::one(Ty::num(Num::ANY))
            }
            "insert" => {
                let value = match args.exact() {
                    Some(2) => args.get(1),
                    Some(3) => args.get(2),
                    _ => args.get(1).or(&args.get(2)),
                };
                let position = self.position_of_item(args);
                for c in classes {
                    self.set_own(c, &position, &value, site);
                }
                Many::none()
            }
            "remove" => {
                let mut ty = Ty::BOTTOM;
                for c in classes {
                    ty.join(&self.read(self.classes[c].elem));
                }
                Many {
                    vals: vec![ty],
                    min: 0,
                    rest: None,
                }
            }
            "sort" => {
                let mut elem = Ty::BOTTOM;
                for c in classes {
                    elem.join(&self.read(self.classes[c].elem));
                }
                let less = args.get(1);
                // `__lt` is for two values of one kind that have it: never for nil.
                if less.has(NIL) && elem.has(TABLE | ty::USER) {
                    self.compared(&elem, &elem, "__lt", site);
                }
                // An order function gets nil where the table has holes, or loses items while it is sorted.
                if !elem.is_bottom() {
                    elem.join(&Ty::NIL);
                }
                if less.has(FUNC) {
                    let given = Many::list(vec![elem.clone(), elem]);
                    self.call(&less.keep(FUNC), &given, site, true);
                }
                Many::none()
            }
            "foreach" | "foreachi" => {
                let (key, value) = match name {
                    "foreach" => self.list(&t),
                    _ => (
                        Ty::int(1.0, SIZE),
                        self.get_key(&t, &Ty::int(1.0, SIZE), site),
                    ),
                };
                let given = self.call(
                    &args.get(1).keep(FUNC),
                    &Many::list(vec![key, value]),
                    site,
                    true,
                );
                Many {
                    vals: vec![given.get(0).without(NIL)],
                    min: 0,
                    rest: None,
                }
            }
            "move" => {
                let target = args.get(4);
                let mut to = target.keep(TABLE);
                if target.has(NIL) || target.is_bottom() {
                    to.join(&t);
                }
                let key = Ty::within(SIZE);
                let mut value = Ty::BOTTOM;
                for c in &classes {
                    value.join(&self.own_key(*c, &key));
                }
                for c in self.classes_of(&to) {
                    self.set_own(c, &key, &value, site);
                }
                self.compared(&to, &t, "__eq", site);
                Many::one(to)
            }
            "new" => {
                let c = self.fresh(site);
                Many::one(Ty::obj(c as Obj))
            }
            "clone" => {
                let copy = self.fresh(site);
                self.mark(copy, Mark::Dynamic);
                let (keys, values) = self.list(&t);
                if !keys.is_bottom() {
                    self.set_own(copy, &keys, &values, site);
                }
                Many::one(Ty::obj(copy as Obj))
            }
            "clear" => {
                for c in classes {
                    if self.is_strange(c) {
                        continue;
                    }
                    self.mark(c, Mark::Listed);
                    self.bear(c, HashSet::default());
                    // A field made later must bring this function back: reading `all` does.
                    self.read(self.classes[c].all);
                    for (_, loc) in self.classes[c].fields.clone() {
                        self.write(loc, &Ty::NIL, site);
                        self.rewrite(loc, Rewrite::Any);
                    }
                }
                Many::none()
            }
            _ => {
                self.list(&t);
                Many::one(Ty::BOOL)
            }
        }
    }

    /// The number a math function gives; None for one that gives none.
    fn math(&mut self, name: &str, args: &Many) -> Option<Num> {
        let number = |i: usize| {
            let ty = args.get(i);
            if ty.has(NUM) && !ty.has(STR) {
                ty.num
            } else {
                Num::ANY
            }
        };
        let unit = Num {
            neg_zero: true,
            nan: true,
            ..Num::ANY
        };
        let a = number(0);
        if args.get(0).is_bottom() {
            return None;
        }
        Some(match name {
            "floor" => a.floor(),
            "ceil" => a.ceil(),
            "abs" => a.abs(),
            "sqrt" => a.sqrt(),
            "max" | "min" => {
                if args.rest.is_some() {
                    return Some(Num::ANY);
                }
                (1..args.vals.len()).fold(a, |n, i| n.pick(number(i), name == "max"))
            }
            "fmod" => {
                let b = number(1);
                if a.lo >= 0.0 && b.lo > 0.0 && !a.neg_zero {
                    a.remainder(b)
                } else {
                    Num::ANY
                }
            }
            "random" => match args.exact() {
                Some(0) => Num {
                    frac: true,
                    ..Num::int(0.0, 1.0)
                },
                Some(1) => span(Num::of(1.0), a),
                Some(2) => span(a, number(1)),
                _ => Num::ANY,
            },
            "sin" | "cos" => Num {
                lo: -1.0,
                hi: 1.0,
                ..unit
            },
            _ => unit,
        })
    }

    fn coroutine(&mut self, name: &str, args: &Many, site: usize) -> Many {
        let first = args.get(0);
        match name {
            "create" | "wrap" => {
                let into = self.given_to_bodies();
                let mut bodies = first.keep(FUNC);
                self.create(site);
                let (given, theirs) =
                    self.raising(|flow| flow.call(&bodies, &Many::any(into.clone()), site, true));
                self.note_bodies(theirs);
                self.give(self.out, &given);
                if bodies.each_builtin().next().is_some() {
                    // `coroutine.wrap(pcall)`: what is passed in is called there.
                    bodies.join(&into.keep(FUNC));
                }
                self.bodies.extend(
                    bodies
                        .each_function()
                        .take_while(|f| *f < BUILTIN)
                        .map(|f| (f - FUNCTION) as FuncId),
                );
                Many::one(match name {
                    "create" => self.own_coroutine(),
                    _ => Ty::obj(builtin("", "wrap")),
                })
            }
            "resume" => {
                self.give(self.into, &args.skip(1));
                let ((), theirs) = self.raising(Self::raise_as_bodies);
                let (given, error) = (self.read(self.out), self.caught(theirs));
                let out = given.clone().or(&error);
                self.outcome = Some((Many::any(given), error.or(&Ty::STR)));
                Many {
                    vals: vec![Ty::BOOL],
                    min: 1,
                    rest: Some(out),
                }
            }
            "yield" => {
                self.wait(site);
                self.give(self.out, args);
                Many::any(self.given_to_waiting())
            }
            "status" => Many::one(Ty::STR),
            "running" => Many::one(self.own_coroutine().or(&Ty::NIL)),
            _ => {
                self.yields.insert(site);
                Many::one(Ty::BOOL)
            }
        }
    }

    fn give(&mut self, loc: usize, values: &Many) {
        for ty in values.vals.iter().chain(&values.rest) {
            self.join(loc, ty);
        }
    }

    fn buffer(&mut self, name: &str, args: &Many, site: usize) -> Many {
        match name {
            "new" => {
                for ty in args.vals.iter().chain(&args.rest) {
                    let options = ty.keep(TABLE);
                    let [_, metas] = ["dict", "metatable"].map(|field| {
                        let list = self.get_field(&options, &Name::from(field.as_bytes()), site);
                        self.get_key(&list.keep(TABLE), &Ty::int(1.0, SIZE), site)
                    });
                    // What any buffer decodes may have them.
                    self.join(self.classes[0].other, &metas.keep(TABLE));
                }
                Many::one(Ty::tags(ty::USER))
            }
            "decode" | "decode " => {
                // Whatever was encoded: a table of a class of its own, with anything in it.
                let c = self.fresh(site);
                let ty = Ty::tags(NIL | ty::BOOL | NUM | STR).or(&Ty::obj(c as Obj));
                for mark in [Mark::Dynamic, Mark::Listed, Mark::Bare] {
                    self.mark(c, mark);
                }
                let key = Ty::tags(NUM | STR | ty::BOOL).or(&Ty::obj(c as Obj));
                self.set_own(c, &key, &ty.without(NIL), site);
                let metas = self.read(self.classes[0].other);
                self.join(self.classes[c].meta, &metas);
                Many::one(ty)
            }
            "get" => Many::any(Ty::STR),
            "tostring" => Many::one(Ty::STR),
            "encode" => {
                self.encoded(&args.get(0));
                Many::one(Ty::STR)
            }
            "__concat" => {
                let (left, right) = (args.get(0), args.get(1));
                let mut metas = Ty::BOTTOM;
                for kind in [&left, &right]
                    .into_iter()
                    .flat_map(|ty| self.owners(ty))
                    .collect::<Vec<_>>()
                {
                    metas.join(&self.metas_of(kind));
                }
                let self_concat = builtin("string.buffer", "__concat");
                let handler = self
                    .handlers(&metas, "__concat", site)
                    .without(NIL)
                    .without_obj(self_concat);
                let mut result = Ty::STR;
                if !handler.is_bottom() {
                    let given = self.call_handler(&handler, &Many::list(vec![left, right]), site);
                    result.join(&given.get(0));
                }
                Many::one(result)
            }
            "__len" => Many::one(Ty::int(0.0, SIZE)),
            _ => {
                for ty in args.vals.iter().skip(1).chain(&args.rest) {
                    self.meta_call(&[ty], "__tostring", &[ty], site);
                    self.encoded(ty);
                }
                Many::one(Ty::tags(ty::USER))
            }
        }
    }

    /// A serialized value's tables are listed, all the way down.
    fn encoded(&mut self, ty: &Ty) {
        let mut next = self.classes_of(ty);
        let mut seen = HashSet::default();
        while let Some(c) = next.pop() {
            if seen.insert(c) {
                let (keys, values) = self.list(&Ty::obj(c as Obj));
                next.extend(self.classes_of(&keys.or(&values)));
            }
        }
    }

    fn hidden(&mut self, name: &str, args: &Many, site: usize) -> Many {
        match name {
            "ipairs_aux" => {
                let value = self.get_key(&args.get(0).keep(TABLE), &Ty::int(1.0, SIZE), site);
                Many {
                    vals: vec![Ty::int(1.0, SIZE).or(&Ty::NIL), value.without(NIL)],
                    min: 1,
                    rest: None,
                }
            }
            "gmatch_aux" => {
                let capture = |position| {
                    if position {
                        Ty::STR.or(&Ty::int(1.0, SIZE))
                    } else {
                        Ty::STR
                    }
                };
                Many::either(self.matches.values().map(|one| match one {
                    Some((n, position)) => Many {
                        vals: vec![capture(*position); *n],
                        min: 0,
                        rest: None,
                    },
                    None => Many::any(capture(true)),
                }))
            }
            "codes_aux" => Many {
                vals: vec![Ty::int(1.0, SIZE).or(&Ty::NIL), Ty::int(0.0, 1_114_111.0)],
                min: 0,
                rest: None,
            },
            // A wrapped coroutine.
            _ => {
                self.raise_as_bodies();
                self.give(self.into, args);
                let out = self.read(self.out);
                Many::any(out)
            }
        }
    }
}

const LOADERS: [&str; 6] = [
    "require",
    "load",
    "loadstring",
    "dofile",
    "loadfile",
    "module",
];

/// The texts `load` may be given, when all are known. A number is text too.
pub fn source_texts(source: &Ty) -> Option<Vec<Name>> {
    match source.num.constant() {
        Some(n) if source.only(NUM) => Some(vec![number::format(n).as_bytes().into()]),
        _ => source
            .strings()
            .filter(|_| !source.has(FUNC | NUM))
            .map(<[Name]>::to_vec),
    }
}

/// Whether `collectgarbage` may collect for this option, and does not only tell or set something.
fn may_collect(option: &Ty) -> bool {
    let others = [
        &b"stop"[..],
        b"restart",
        b"count",
        b"setpause",
        b"setstepmul",
    ];
    let harmless = |options: &[Name]| options.iter().all(|option| others.contains(&&option[..]));
    !(option.only(STR) && option.strings().is_some_and(harmless))
}

/// Whether a library function changes its first argument, which may be one of the program's own, past metamethods.
fn writes_unseen(library: &str, name: &str) -> bool {
    matches!(
        (library, name),
        ("_G", "setmetatable" | "setfenv") | ("table.*", "clear") | ("package", "seeall")
    )
}

pub(super) fn is_loader(f: Obj) -> bool {
    static FUNCTIONS: LazyLock<[Obj; LOADERS.len()]> =
        LazyLock::new(|| LOADERS.map(|name| builtin("_G", name)));
    f >= BUILTIN && FUNCTIONS.contains(&f)
}

/// Loaders that give the function they make, or nil and why there is none.
pub(super) fn gives_code(f: Obj) -> bool {
    static FUNCTIONS: LazyLock<[Obj; 3]> =
        LazyLock::new(|| ["load", "loadstring", "loadfile"].map(|name| builtin("_G", name)));
    f >= BUILTIN && FUNCTIONS.contains(&f)
}

/// Functions that say first whether the call they make failed.
pub(super) fn is_protected(f: Obj) -> bool {
    static FUNCTIONS: LazyLock<[Obj; 3]> = LazyLock::new(|| {
        [("_G", "pcall"), ("_G", "xpcall"), ("coroutine", "resume")]
            .map(|(library, name)| builtin(library, name))
    });
    f >= BUILTIN && FUNCTIONS.contains(&f)
}

/// Functions that take the level of a calling function.
pub(super) fn is_level(f: Obj) -> bool {
    static FUNCTIONS: LazyLock<[Obj; 2]> =
        LazyLock::new(|| ["getfenv", "setfenv"].map(|name| builtin("_G", name)));
    f >= BUILTIN && FUNCTIONS.contains(&f)
}

/// Whether what such a function is given may be a level only a record of all calls could tell the function of. Level 0 is
/// the globals: `getfenv` knows them, `setfenv` cannot replace them.
fn is_level_of_a_call(name: &str, given: &Ty) -> bool {
    is_level_from(given, if name == "setfenv" { 0 } else { 1 })
}

/// Whether a call of a function may be one of `error` about a caller of whoever makes it: `error(message, 2)`.
pub(super) fn is_error_from_afar(function: &Ty, level: &Ty) -> bool {
    function.has_function(builtin("_G", "error")) && is_level_from(level, 2)
}

/// Whether a value may be so high a level: a number or a text that is one, without its fraction.
fn is_level_from(given: &Ty, least: i64) -> bool {
    let is_one = |n: f64| number::truncate(n) >= least;
    let is_text_of_one =
        |text: &Name| number::parse(text).is_some_and(|n| n.is_finite() && is_one(n));
    let texts = given.strings();
    (given.has(NUM) && is_one(given.num.hi))
        || (given.has(STR) && texts.is_none_or(|texts| texts.iter().any(is_text_of_one)))
}

/// The integers `math.random(low, high)` picks from.
fn span(low: Num, high: Num) -> Num {
    let (low, high) = (low.floor(), high.floor());
    Num {
        lo: low.lo,
        hi: high.hi.max(low.lo),
        frac: low.is_exact() && !high.is_exact(),
        neg_zero: false,
        nan: !low.is_exact() || !high.is_exact(),
        far: false,
    }
}

/// A pattern's captures, and whether each is a position: `None` where only the run can tell what is wrong with it.
fn captures(pattern: &[u8], anchors: bool) -> Option<Vec<bool>> {
    let parsed = luagee_core::pattern::AnalyzedPattern::parse(pattern, anchors)?;
    Some(parsed.captures().to_vec())
}

/// Whether a compiled Lua function body is syntactically frame-blind as an `xpcall` error handler (zero calls,
/// globals, metamethods, allocations, or loops).
pub(crate) fn hir_is_frame_blind(func: &super::super::hir::Func) -> bool {
    block_is_frame_blind(&func.body)
}

fn block_is_frame_blind(block: &super::super::hir::Block) -> bool {
    use super::super::hir::Stat;
    block.statements.iter().all(|stmt| match stmt {
        Stat::Local { values, .. } => values.iter().all(expr_is_frame_blind),
        Stat::Assign {
            targets, values, ..
        } => {
            targets
                .iter()
                .all(|target| matches!(target.kind, Kind::Var(_)))
                && values.iter().all(expr_is_frame_blind)
        }
        Stat::Do(inner) => block_is_frame_blind(inner),
        Stat::If { arms, otherwise } => {
            arms.iter()
                .all(|(cond, body, _)| expr_is_frame_blind(cond) && block_is_frame_blind(body))
                && otherwise.as_ref().is_none_or(block_is_frame_blind)
        }
        Stat::Return(values, _) => values.iter().all(expr_is_frame_blind),
        Stat::Burn(_) => true,
        Stat::Call(_)
        | Stat::While { .. }
        | Stat::Repeat { .. }
        | Stat::NumericFor { .. }
        | Stat::GenericFor { .. }
        | Stat::Break
        | Stat::Goto(_)
        | Stat::Label { .. } => false,
    })
}

fn expr_is_frame_blind(expr: &Expr) -> bool {
    match &expr.kind {
        Kind::Nil | Kind::Bool(_) | Kind::Num(_) | Kind::Str(_) | Kind::Dots | Kind::Var(_) => true,
        Kind::Not(inner) | Kind::One(inner) => expr_is_frame_blind(inner),
        Kind::And(left, right, _) | Kind::Or(left, right, _) => {
            expr_is_frame_blind(left) && expr_is_frame_blind(right)
        }
        Kind::Func(_)
        | Kind::Table(_)
        | Kind::Global(_)
        | Kind::Index(_, _)
        | Kind::Call(_, _)
        | Kind::Method(_, _, _)
        | Kind::Binary(_, _, _)
        | Kind::Concat(_)
        | Kind::Neg(_)
        | Kind::Len(_) => false,
    }
}

/// Whether a `string.format` template contains any `%p` conversion directive.
fn format_uses_pointer(fmt: &[u8]) -> bool {
    let mut i = 0;
    while i < fmt.len() {
        if fmt[i] != b'%' {
            i += 1;
            continue;
        }
        i += 1;
        if i >= fmt.len() {
            break;
        }
        if fmt[i] == b'%' {
            i += 1;
            continue;
        }
        while i < fmt.len() && matches!(fmt[i], b'-' | b'+' | b' ' | b'#' | b'0') {
            i += 1;
        }
        for _ in 0..2 {
            if i < fmt.len() && fmt[i].is_ascii_digit() {
                i += 1;
            } else {
                break;
            }
        }
        if i < fmt.len() && fmt[i] == b'.' {
            i += 1;
            for _ in 0..2 {
                if i < fmt.len() && fmt[i].is_ascii_digit() {
                    i += 1;
                } else {
                    break;
                }
            }
        }
        if i < fmt.len() {
            if fmt[i] == b'p' {
                return true;
            }
            i += 1;
        }
    }
    false
}

impl Many {
    /// The functions of `math` that give more than one number, or none.
    fn with(mut self, name: &str) -> Many {
        match name {
            "modf" | "frexp" => Many::list(vec![self.vals.swap_remove(0), Ty::num(Num::ANY)]),
            "randomseed" => Many::none(),
            _ => self,
        }
    }
}
