//! Places the program asks for and never sets, where code nobody knows can get at them.
//!
//! An optional hook, a setting that has a default, a list that others add to: by itself the program finds nothing there,
//! wherever it looks. It asks because others may set it, and the first of them that does would end all that is compiled
//! for nothing being there. So such a place may hold anything from the start.
//!
//! That goes by what an operation finds in all the tables it may be asked of, and in what their metatables lead to. Where
//! some have a field and others lack it, as the objects of a class and the class itself do, the program sets it where it
//! belongs, and strangers hardly ever do elsewhere: to expect that would cost each method what it knows of its object.
//! An operation that may find anything at all, since one of the tables may be anybody's, has nothing of the kind to lose.

use std::collections::BTreeSet;
use std::rc::Rc;

use super::super::hir::{Block, Expr, FuncId, Kind, Name, Part, Stat, VarId};
use super::super::map::{HashMap, HashSet};
use super::super::set::Set;
use super::super::ty::{BUILTIN, FUNCTION, NIL, NUM, Obj, STR, Ty};
use super::strangers::Varying;
use super::{ClassId, Flow, LocId};
use crate::rt::lib;

/// What other versions of Lua have besides, by library. A program asks for it to find out which of them runs it, before
/// it takes something else, and nobody adds it afterwards.
const ELSEWHERE: [(&str, &[&str]); 7] = [
    ("_G", &["bit32", "jit", "rawlen", "warn", "_ENV"]),
    ("coroutine", &["close", "isyieldable"]),
    (
        "debug",
        &["getuservalue", "setuservalue", "upvalueid", "upvaluejoin"],
    ),
    ("math", &["tointeger", "type", "ult"]),
    ("package", &["config", "searchers", "searchpath"]),
    ("string", &["pack", "packsize", "unpack"]),
    ("table", &["clear", "move", "new", "pack", "unpack"]),
];

/// Whether a place of a type never holds a value.
fn is_nothing(ty: &Ty) -> bool {
    !ty.has(!NIL)
}

/// What an operation finds by what the program sets.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Finds {
    Nothing,
    Something,
    /// Any value whatever.
    Anything,
}

/// The search through the program's code.
struct Search<'a, 'f> {
    flow: &'a Flow<'f>,
    /// What strangers can get at.
    known: &'a BTreeSet<Obj>,
    any: &'a Ty,
    found: &'a mut Varying,
    /// The places without a value that operations ask which find something elsewhere, or may find anything.
    relied_on: BTreeSet<LocId>,
    indifferent: BTreeSet<LocId>,
    /// What [`Search::searched`] found, by the number of the set and whether the value may be a string.
    searched: HashMap<(u32, bool), Rc<[ClassId]>>,
    /// Interned sets already inspected by [`Search::looked_through`] and [`Search::listing`].
    looked: HashSet<u32>,
    listed: HashSet<u32>,
    /// The function whose code is looked at.
    f: FuncId,
}

impl Flow<'_> {
    /// Finds such places among all that strangers can get at, and what they are likely to store there.
    pub(super) fn find_unset(&self, known: &BTreeSet<Obj>, any: &Ty, found: &mut Varying) {
        let mut search = Search {
            flow: self,
            known,
            any,
            found,
            relied_on: BTreeSet::new(),
            indifferent: BTreeSet::new(),
            searched: HashMap::default(),
            looked: HashSet::default(),
            listed: HashSet::default(),
            f: self.main,
        };
        for (f, func) in self.hir.funcs.iter().enumerate() {
            if self.infos[f].reached && f != self.anyone {
                search.f = f;
                // The chunks of a program without a host run once. What is not there by then they do without.
                let once = func.parent.is_none() && !self.is_hosted();
                search.block(&func.body, once);
            }
        }
        for var in self.set_by_others(known) {
            let loc = self.vars[var];
            if self.is_unset(loc) {
                search.note(loc, any);
            }
        }
        for loc in &search.indifferent - &search.relied_on {
            search.note(loc, any);
        }
    }

    /// Whether the program reads a place that it never stores a value in.
    fn is_unset(&self, loc: LocId) -> bool {
        !self.locs[loc].is_unread() && is_nothing(&self.locs[loc].ty)
    }

    /// The variables of the program that functions set which it never calls itself, though strangers may.
    pub(super) fn set_by_others(&self, known: &BTreeSet<Obj>) -> BTreeSet<VarId> {
        let functions = known.range(FUNCTION..BUILTIN);
        let functions = functions.map(|f| (f - FUNCTION) as FuncId);
        let mut set = BTreeSet::new();
        for f in functions.filter(|f| !self.infos[*f].reached) {
            self.set_in(&self.hir.funcs[f].body, &mut set);
        }
        set.retain(|var| self.infos[self.hir.vars[*var].func].reached);
        set
    }

    /// The variables a block sets, in the functions inside it, too.
    fn set_in(&self, block: &Block, set: &mut BTreeSet<VarId>) {
        fn expr(flow: &Flow<'_>, e: &Expr, set: &mut BTreeSet<VarId>) {
            if let Kind::Func(f) = e.kind {
                flow.set_in(&flow.hir.funcs[f].body, set);
            }
            e.children(&mut |child| expr(flow, child, set));
        }
        for statement in &block.statements {
            if let Stat::Assign { targets, .. } = statement {
                set.extend(targets.iter().filter_map(|target| match target.kind {
                    Kind::Var(var) => Some(var),
                    _ => None,
                }));
            }
            statement.parts(&mut |part| match part {
                Part::Expr(e) => expr(self, e, set),
                Part::Block(b) => self.set_in(b, set),
            });
        }
    }
}

impl Search<'_, '_> {
    fn note(&mut self, loc: LocId, ty: &Ty) {
        let place = (self.flow.locs[loc].age, loc);
        self.found.entry(place).or_default().join(ty);
    }

    /// `once`: the code runs once at most.
    fn block(&mut self, block: &Block, once: bool) {
        for (i, statement) in block.statements.iter().enumerate() {
            // What follows a label may be gone back to.
            let once = once && !(0..=i).any(|i| block.loop_at(i).is_some());
            if let (Stat::GenericFor { values, .. }, false) = (statement, once) {
                self.listing(values);
            }
            let once = once && !statement.is_loop();
            let targets = match statement {
                Stat::Assign { targets, .. } => &targets[..],
                _ => &[],
            };
            statement.parts(&mut |part| match part {
                Part::Expr(_) if once => {}
                // What is there before a store nobody asks.
                Part::Expr(e) if targets.iter().any(|target| target.id == e.id) => {
                    e.children(&mut |child| self.expr(child));
                }
                Part::Expr(e) => self.expr(e),
                Part::Block(b) => self.block(b, once),
            });
        }
    }

    fn expr(&mut self, e: &Expr) {
        let flow = self.flow;
        let given = &flow.types[e.id];
        match &e.kind {
            Kind::Index(object, key) => {
                self.asked(&flow.types[object.id], &flow.types[key.id], given);
            }
            Kind::Global(name) => {
                let globals = &flow.locs[flow.infos[self.f].env].ty;
                self.asked(globals, &Ty::string(name), given);
            }
            Kind::Method(object, name, _) => {
                let method = flow.callees.get(&e.id).cloned().unwrap_or_default();
                self.asked(&flow.types[object.id], &Ty::string(name), &method);
            }
            Kind::Call(callee, args) if flow.types[callee.id].each_builtin().next().is_some() => {
                for arg in args {
                    self.looked_through(&flow.types[arg.id]);
                }
            }
            _ => {}
        }
        e.children(&mut |child| self.expr(child));
    }

    /// The tables of the program among some values that strangers can get at, but for those that say which modules there
    /// are: that is asked of whoever runs the program.
    fn tables(&self, ty: &Ty) -> Vec<ClassId> {
        let flow = self.flow;
        let mut tables = flow.classes_of(ty);
        if ty.has(STR) {
            tables.extend(lib::library("string").map(|string| flow.class(string.at())));
        }
        let modules = [lib::LOADED, lib::PRELOAD, lib::LOADERS].map(|table| flow.class(table.at()));
        tables.retain(|c| !modules.contains(c) && self.known.contains(&(*c as Obj)));
        tables
    }

    /// Tables are asked for what is under a key, and so is what their metatables lead to. That gives `given`.
    fn asked(&mut self, object: &Ty, key: &Ty, given: &Ty) {
        let finds = match given {
            _ if is_nothing(given) => Finds::Nothing,
            _ if self.flow.holds_anything(given) => Finds::Anything,
            _ => Finds::Something,
        };
        for &c in &*self.searched(object) {
            self.asked_of(c, key, finds);
        }
    }

    /// The tables among some values and what their metatables lead to, in the order they are asked. Most operations ask
    /// one of a few large sets, so each interned set is followed once.
    fn searched(&mut self, object: &Ty) -> Rc<[ClassId]> {
        let asked = (object.objs.as_ref().map_or(0, Set::id), object.has(STR));
        if let Some(tables) = self.searched.get(&asked) {
            return tables.clone();
        }
        #[cfg(test)]
        if object.objs.is_some() {
            self.flow
                .trial
                .unset_sets
                .set(self.flow.trial.unset_sets.get() + 1);
        }
        let mut tables = self.tables(object);
        let mut met: HashSet<ClassId> = tables.iter().copied().collect();
        let mut seen_metas: HashSet<u32> = HashSet::default();
        let mut seen_index: HashSet<(u32, bool)> = HashSet::default();
        let mut at = 0;
        while let Some(&c) = tables.get(at) {
            at += 1;
            let meta_ty = &self.flow.locs[self.flow.classes[c].meta].ty;
            let Some(meta_set) = &meta_ty.objs else {
                continue;
            };
            if !seen_metas.insert(meta_set.id()) {
                continue;
            }
            #[cfg(test)]
            self.flow
                .trial
                .unset_sets
                .set(self.flow.trial.unset_sets.get() + 1);
            for meta in self.flow.classes_of(meta_ty) {
                if let Some(index) = self.flow.find_field(meta, b"__index") {
                    let index_ty = &self.flow.locs[index].ty;
                    let key = (index_ty.objs.as_ref().map_or(0, Set::id), index_ty.has(STR));
                    if key != (0, false) && seen_index.insert(key) {
                        #[cfg(test)]
                        if index_ty.objs.is_some() {
                            self.flow
                                .trial
                                .unset_sets
                                .set(self.flow.trial.unset_sets.get() + 1);
                        }
                        let next = self.tables(index_ty);
                        tables.extend(next.into_iter().filter(|c| met.insert(*c)));
                    }
                }
            }
        }
        let tables: Rc<[ClassId]> = tables.into();
        self.searched.insert(asked, tables.clone());
        tables
    }

    fn asked_of(&mut self, c: ClassId, key: &Ty, finds: Finds) {
        let class = &self.flow.classes[c];
        let mut places = Vec::new();
        match key.strings() {
            Some(names) => {
                let names = names.iter().filter(|name| self.may_come(c, name));
                places.extend(names.filter_map(|name| self.flow.find_field(c, name)));
            }
            None if key.has(STR) => places.push(class.all),
            None => {}
        }
        places.extend(key.has(NUM).then_some(class.elem));
        places.extend(key.has(!(NUM | STR | NIL)).then_some(class.other));
        places.retain(|loc| self.flow.is_unset(*loc));
        match finds {
            Finds::Nothing => self.note_unset(&places),
            Finds::Something => self.relied_on.extend(places),
            Finds::Anything => self.indifferent.extend(places),
        }
    }

    /// Whether others are likely to give tables of a class a field that these lack.
    fn may_come(&self, c: ClassId, name: &Name) -> bool {
        let class = &self.flow.classes[c];
        let is_elsewhere = ELSEWHERE.iter().any(|(library, names)| {
            lib::library(library).is_some_and(|library| library.at() == c)
                && names.iter().any(|own| own.as_bytes() == &name[..])
        });
        !is_elsewhere
            && !name.starts_with(b"__")
            && !class.given.contains_key(name)
            && !class.born.contains(name)
    }

    fn note_unset(&mut self, places: &[LocId]) {
        for &loc in places {
            if self.flow.is_unset(loc) {
                self.note(loc, self.any);
            }
        }
    }

    /// The tables that a loop goes through, or a function of the library: there may be something in them if there is
    /// nothing in any.
    fn looked_through(&mut self, tables: &Ty) {
        let Some(set) = &tables.objs else {
            return;
        };
        if !self.looked.insert(set.id()) {
            return;
        }
        let flow = self.flow;
        let places = |c: &ClassId| {
            let class = &flow.classes[*c];
            [class.elem, class.other, class.all]
        };
        #[cfg(test)]
        flow.trial.unset_sets.set(flow.trial.unset_sets.get() + 1);
        let tables = flow.classes_of(tables);
        let mut all = tables.iter().flat_map(places);
        if all.all(|loc| is_nothing(&flow.locs[loc].ty)) {
            for c in tables.iter().filter(|c| self.known.contains(&(**c as Obj))) {
                self.note_unset(&places(c));
                self.note_keys(*c, &self.any.without(NIL));
            }
        }
    }

    /// The same of the values of a loop: what it goes through is the second. Tables with names may get more of them.
    fn listing(&mut self, values: &[Expr]) {
        let flow = self.flow;
        let state = match values {
            [one] => flow.many.get(&one.id).map(|many| many.get(1)),
            [_, state, ..] => Some(flow.types[state.id].clone()),
            [] => None,
        };
        let state = state.unwrap_or_default();
        self.looked_through(&state);
        let Some(set) = &state.objs else {
            return;
        };
        if !self.listed.insert(set.id()) {
            return;
        }
        #[cfg(test)]
        flow.trial.unset_sets.set(flow.trial.unset_sets.get() + 1);
        for c in flow.classes_of(&state) {
            let class = &flow.classes[c];
            let mut fields = class.fields.iter().map(|(_, loc)| &flow.locs[*loc].ty);
            let has_names = flow.locs[class.keys].ty.has(STR) || fields.any(|ty| !is_nothing(ty));
            if has_names && self.known.contains(&(c as Obj)) {
                self.note_keys(c, &Ty::STR);
            }
        }
    }

    fn note_keys(&mut self, c: ClassId, keys: &Ty) {
        let loc = self.flow.classes[c].keys;
        if !self.flow.locs[loc].is_unread() {
            self.note(loc, keys);
        }
    }
}
