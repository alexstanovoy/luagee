//! Code nobody knows, in a program that is analysed as if there were none.
//!
//! Such code (strangers, for short: what a loaded chunk or an unknown host brings) runs only where the program lets it:
//! at a call of a function nobody knows, in a metamethod, while a coroutine waits. Between those sites nothing changes
//! that the program does not change itself. So what the analysis finds of the program alone holds until a stranger
//! stores something else, and the runtime sees each of their stores: what a place may hold is a *fact* it is given.
//!
//! What strangers can get at is not united with anything. A value of theirs is of the one class that stands for all
//! their tables, or the one function that stands for theirs; either may be one of the program's own in disguise, which
//! is why nothing but the most general code may use it.
//!
//! A fact that is as narrow as the analysis can make it would be broken by the most harmless store: a program that only
//! ever sets a speed to 5 and 6 would mind a 7. So once all is known, the places strangers can get at are given what
//! their values have in common instead, unless one value is stored there once and for all.

use std::collections::{BTreeMap, BTreeSet};

use super::super::hir::{Block, Expr, FuncId, Kind, Name, Part, Stat, VarId};
use super::super::map::{HashMap, HashSet};
use super::super::set::Set;
use super::super::ty::{self, BUILTIN, FUNCTION, HOST, NIL, NUM, Obj, STR, Ty};
use super::builtins::{GUESSED_TEXT, GUESSES, builtin, gives_code};
use super::order::Order;
use super::replay::{Deed, Visit, short};
use super::{Age, ClassId, Flow, GLOBALS, LocId, Many};
use crate::rt::lib;

/// Places by age, the oldest first, and what strangers are likely to store in each.
pub(super) type Varying = BTreeMap<(Age, LocId), Ty>;

pub struct Strangers {
    /// All tables whose maker nobody knows.
    pub class: ClassId,
    /// Where strangers may run, by the expression's number: somewhere, while another coroutine does.
    pub sites: HashSet<usize>,
    /// Those of them where the running code may call one, and those where it waits to be resumed.
    pub meetings: HashSet<usize>,
    pub pauses: HashSet<usize>,
    /// The expressions that make a coroutine of a function, which are among its calls.
    pub creations: HashSet<usize>,
    /// Where the library stores something in a table it is given, which nobody need look at if the program made that.
    pub stores: HashSet<usize>,
    /// The calls of library functions that ask for something only a run can tell.
    pub untold: HashSet<usize>,
    /// The functions of the sources each call of a loader was ever known to be given.
    loaded: BTreeMap<usize, BTreeSet<FuncId>>,
    /// The tables and functions the program hands them, by itself.
    handed: Option<Set>,
    /// The sets already handed over in this pass, by `Set::id`.
    handed_sets: HashSet<u32>,
    /// Cached `familiar` results by `Set::id`.
    familiar: HashMap<u32, Ty>,
    /// All they can get at.
    pub known: BTreeSet<Obj>,
    /// The places whose types are what their values have in common; and which of them take any number of values, however
    /// often the program gives the same: parameters, what tables have under keys that are not told apart, and variables
    /// that functions set which only strangers call.
    wide: HashSet<LocId>,
    plural: HashSet<LocId>,
    /// The places the program's author says anybody may change, and those they are likely to.
    varies: Vec<Name>,
    pub(super) varying: Varying,
    /// The call being walked asks for something only a run can tell.
    asks: bool,
    /// The call being walked is one of `require` that a protected call makes itself.
    tries: bool,
    /// The call being walked may raise an error of theirs, and is a protected one.
    raises: bool,
    protects: bool,
    /// The functions that may, and whether a coroutine's may.
    raising: HashMap<FuncId, LocId>,
    bodies_raise: LocId,
    /// The functions in which a coroutine waits, and whether strangers may resume it there; and whether they can get at
    /// the coroutines of the program at all.
    waiting: HashMap<FuncId, LocId>,
    resumed: LocId,
    /// The call being walked is one of `coroutine.yield` itself.
    waits_in_sight: bool,
    /// The files that the program is compiled with though it is only known how their names begin, and how much text they
    /// have; and whether that is all there is room for.
    guessed: HashSet<Name>,
    guessed_text: usize,
    is_full: bool,
    /// The table chunks have their globals in when they are loaded: the program's, for all it knows by itself.
    environment: LocId,
    /// They are a host's, which may give userdata of its own from the start.
    pub hosted: bool,
    /// Compiled code asks after every operation that may call anything whether it must be left, for tests.
    pub everywhere: bool,
}

/// Any value whatever.
fn anything(class: ClassId) -> Ty {
    Ty::tags(NIL | ty::BOOL | NUM | STR | ty::USER | ty::THREAD)
        .or(&Ty::obj(class as Obj))
        .or(&Ty::obj(HOST))
}

/// Whether a value may be a coroutine that the program made, or the function it resumes one with.
fn may_be_own_coroutine(ty: &Ty) -> bool {
    let mut library = ty.each_builtin();
    ty.own_thread || library.any(|function| function == builtin("", "wrap"))
}

impl Strangers {
    /// A place is no more; its number may be given to another.
    pub(super) fn forget_place(&mut self, loc: LocId) {
        self.wide.remove(&loc);
        self.plural.remove(&loc);
    }

    /// The places that are its own.
    #[cfg(test)]
    pub(super) fn places(&self) -> Vec<LocId> {
        let by_function = self.raising.values().chain(self.waiting.values());
        by_function
            .copied()
            .chain([self.bodies_raise, self.resumed, self.environment])
            .collect()
    }

    /// What the last pass found.
    #[cfg(test)]
    pub(super) fn found(&self) -> ([BTreeSet<usize>; 6], Option<&Set>) {
        let sites = [
            &self.sites,
            &self.meetings,
            &self.pauses,
            &self.creations,
            &self.stores,
            &self.untold,
        ];
        let in_order = |sites: &HashSet<usize>| sites.iter().copied().collect();
        (sites.map(in_order), self.handed.as_ref())
    }

    /// Whether it knows a place by its number.
    #[cfg(test)]
    pub(super) fn names(&self, loc: LocId) -> bool {
        self.wide.contains(&loc) || self.varying.keys().any(|(_, varying)| *varying == loc)
    }
}

impl Flow<'_> {
    /// From here on the program may run code nobody knows. `varies`: the places its author says such code changes.
    /// `everywhere`: any operation is taken for one in which it does.
    pub fn meet_strangers(&mut self, varies: &[String], everywhere: bool) {
        let hosted = self.outside.is_some();
        if !hosted {
            self.make_host(&super::host::Host::default(), &[]);
        }
        let class = self.outside.as_ref().map_or(0, |outside| outside.class);
        let [bodies_raise, resumed, environment] = [(); 3].map(|()| self.new_loc());
        let varies = varies.iter().map(|path| Name::from(path.as_bytes()));
        self.strangers = Some(Strangers {
            class,
            sites: HashSet::default(),
            meetings: HashSet::default(),
            pauses: HashSet::default(),
            creations: HashSet::default(),
            stores: HashSet::default(),
            untold: HashSet::default(),
            loaded: BTreeMap::new(),
            handed: None,
            handed_sets: HashSet::default(),
            familiar: HashMap::default(),
            known: BTreeSet::new(),
            wide: HashSet::default(),
            plural: HashSet::default(),
            varies: varies.collect(),
            varying: Varying::new(),
            asks: false,
            tries: false,
            raises: false,
            protects: false,
            raising: HashMap::default(),
            bodies_raise,
            waiting: HashMap::default(),
            resumed,
            waits_in_sight: false,
            guessed: HashSet::default(),
            guessed_text: 0,
            is_full: false,
            environment,
            hosted,
            everywhere,
        });
        self.seed_host();
        self.seed_strangers();
    }

    /// Whether code nobody knows may run besides the program's.
    pub fn loads_more(&self) -> bool {
        self.strangers.is_some()
    }

    /// What is there of them before any walk.
    pub(super) fn seed_strangers(&mut self) {
        if let Some(strangers) = &mut self.strangers {
            strangers.sites.clear();
            strangers.meetings.clear();
            strangers.pauses.clear();
            strangers.creations.clear();
            strangers.stores.clear();
            strangers.untold.clear();
            strangers.handed = None;
            strangers.handed_sets.clear();
        }
        if let Some(environment) = self.strangers.as_ref().map(|s| s.environment) {
            self.join(environment, &Ty::obj(GLOBALS as Obj));
        }
        for (loc, ty) in self.varying_places() {
            self.join(loc, &ty);
        }
    }

    fn varying_places(&self) -> Vec<(LocId, Ty)> {
        let varying = self.strangers.iter().flat_map(|s| &s.varying);
        varying.map(|((_, loc), ty)| (*loc, ty.clone())).collect()
    }

    /// The type of what a stranger gives.
    pub(super) fn anything(&self) -> Option<Ty> {
        self.strangers.as_ref().map(|s| anything(s.class))
    }

    /// Whether a class stands for the strangers' tables.
    pub fn is_strange(&self, c: ClassId) -> bool {
        self.strangers.as_ref().is_some_and(|s| s.class == c)
    }

    /// Whether the call of a library function asks for something only a run can tell.
    pub fn is_untold(&self, site: usize) -> bool {
        self.strangers
            .as_ref()
            .is_some_and(|s| s.untold.contains(&site))
    }

    /// Whether a value may be a table or a function whose maker nobody knows.
    pub fn may_be_strange(&self, ty: &Ty) -> bool {
        let (Some(strangers), Some(objs)) = (&self.strangers, &ty.objs) else {
            return false;
        };
        objs.contains(strangers.class as Obj) || ty.each_of_host().any(|o| self.is_strangers(o))
    }

    /// Whether an object stands for those of strangers. What some functions of a host do is known.
    pub fn is_strangers(&self, o: Obj) -> bool {
        match o {
            HOST.. => self.promise(o).is_none(),
            FUNCTION.. => false,
            _ => self.is_strange(self.class(o as ClassId)),
        }
    }

    /// Whether the program itself gives strangers a function. They may find others: in a branch it never takes, or among
    /// those under way.
    pub fn is_function_known(&self, f: FuncId) -> bool {
        self.strangers
            .as_ref()
            .is_some_and(|s| s.known.contains(&(FUNCTION + f as Obj)))
    }

    /// Notes that strangers may run at an expression.
    pub(super) fn touch(&mut self, site: usize) {
        if self.strangers.is_some() {
            self.visit(Visit::Meeting, site);
            // They may wait there for another coroutine.
            self.yields.insert(site);
            self.collects.insert(site);
        }
    }

    /// Notes that strangers may have run after an expression, whoever called them, and left garbage.
    pub(super) fn disturb(&mut self, site: usize) {
        if self.strangers.is_some() {
            self.visit(Visit::Site, site);
            self.collects.insert(site);
        }
    }

    /// Notes what an expression does.
    pub(super) fn visit(&mut self, visit: Visit, site: usize) {
        self.record(|_| Deed::Visit(short(site), visit));
        self.add_visit(visit, site);
    }

    pub(super) fn add_visit(&mut self, visit: Visit, site: usize) {
        if matches!(visit, Visit::HostCall | Visit::Site | Visit::Meeting) {
            self.host_calls.insert(site);
        }
        let Some(strangers) = &mut self.strangers else {
            return;
        };
        if matches!(visit, Visit::Site | Visit::Meeting) {
            strangers.sites.insert(site);
        }
        match visit {
            Visit::HostCall | Visit::Site => false,
            Visit::Meeting => strangers.meetings.insert(site),
            Visit::Pause => strangers.pauses.insert(site),
            Visit::Creation => strangers.creations.insert(site),
            Visit::Store => strangers.stores.insert(site),
            Visit::Untold => strangers.untold.insert(site),
        };
    }

    /// Notes that a coroutine waits at an expression.
    pub(super) fn wait(&mut self, site: usize) {
        self.yields.insert(site);
        self.disturb(site);
        self.visit(Visit::Pause, site);
    }

    /// Notes a call that makes a coroutine of some functions.
    pub(super) fn create(&mut self, site: usize) {
        self.visit(Visit::Creation, site);
    }

    /// Notes that strangers have some values from here on.
    pub(super) fn hand_over(&mut self, ty: &Ty) {
        if let Some(resumed) = self.strangers.as_ref().map(|s| s.resumed)
            && may_be_own_coroutine(ty)
        {
            self.join(resumed, &Ty::bool(true));
        }
        if let (Some(_), Some(objs)) = (&self.strangers, &ty.objs) {
            self.record(|_| Deed::HandOver(objs.clone()));
            self.add_handed(objs);
        }
    }

    pub(super) fn add_handed(&mut self, objs: &Set) {
        if let Some(strangers) = &mut self.strangers
            && strangers.handed_sets.insert(objs.id())
        {
            strangers.handed = Some(match &strangers.handed {
                Some(before) => before.union(objs),
                None => objs.clone(),
            });
        }
    }

    /// Calls what may be any function with some arguments.
    pub(super) fn call_stranger(&mut self, args: &Many, site: usize) -> Many {
        for ty in args.vals.iter().chain(&args.rest) {
            self.hand_over(ty);
        }
        self.touch(site);
        self.raise();
        Many::any(self.anything().unwrap_or_default())
    }

    /// Whether a type allows any value there is.
    pub fn holds_anything(&self, ty: &Ty) -> bool {
        self.anything().is_some_and(|any| {
            let mut both = ty.clone();
            !both.join(&any)
        })
    }

    /// The places that are no table's and no variable's, in the order the runtime knows them by.
    pub fn special_places(&self) -> [LocId; 6] {
        let none = &self.classes[0];
        // Only a program with strangers is asked.
        let environment = self.strangers.as_ref().map_or(0, |s| s.environment);
        [
            self.thrown,
            self.into,
            self.out,
            none.meta,
            none.other,
            environment,
        ]
    }

    /// The table that a chunk loaded by the function being walked has its globals in.
    pub(super) fn environment_of_chunks(&mut self) -> Ty {
        match self.strangers.as_ref().map(|s| s.environment) {
            Some(environment) => self.read(environment),
            None => Ty::obj(GLOBALS as Obj),
        }
    }

    /// The class of the tables that a call of the library makes, in a program where the runtime must know it.
    pub fn made_by_library(&self, site: usize) -> Option<ClassId> {
        self.strangers.as_ref()?;
        let c = self.class(*self.class_of.get(&site)?);
        self.classes[c].foreign.then_some(c)
    }

    // --- errors of theirs -----------------------------------------------------------------------------------

    /// Notes that an error nobody knows may come up here.
    pub(super) fn raise(&mut self) {
        if self.strangers.is_none() {
            return;
        }
        if let Some(strangers) = &mut self.strangers {
            strangers.raises = true;
            if strangers.protects {
                // It is caught there, and no caller of this function sees it.
                return;
            }
        }
        let loc = self.raised_by(self.cur);
        self.join(loc, &Ty::bool(true));
    }

    /// Notes an error the program raises.
    pub(super) fn throw(&mut self, error: &Ty) {
        // What may be a table of theirs may be anything; one of their functions is no more than that.
        if error.classes().any(|class| self.is_strange(class)) {
            self.raise();
        } else {
            self.join(self.thrown, error);
        }
    }

    fn raised_by(&mut self, f: FuncId) -> LocId {
        let known = self.strangers.as_ref().and_then(|s| s.raising.get(&f));
        if let Some(loc) = known {
            return *loc;
        }
        let loc = self.new_loc();
        if let Some(strangers) = &mut self.strangers {
            strangers.raising.insert(f, loc);
        }
        loc
    }

    /// The same for a call of the program's own function.
    pub(super) fn raise_as(&mut self, f: FuncId) {
        if self.strangers.is_some() {
            let loc = self.raised_by(f);
            if !self.read(loc).is_bottom() {
                self.raise();
            }
        }
    }

    /// The same for a coroutine that is resumed.
    pub(super) fn raise_as_bodies(&mut self) {
        if let Some(loc) = self.strangers.as_ref().map(|s| s.bodies_raise)
            && !self.read(loc).is_bottom()
        {
            self.raise();
        }
    }

    pub(super) fn note_bodies(&mut self, raise: bool) {
        if let (Some(strangers), true) = (&self.strangers, raise) {
            self.join(strangers.bodies_raise, &Ty::bool(true));
        }
    }

    // --- coroutines that they resume --------------------------------------------------------------------------

    /// The type of a coroutine that the program makes, or runs in. Where there are others it is told from those.
    pub(super) fn own_coroutine(&self) -> Ty {
        Ty {
            own_thread: self.strangers.is_some(),
            ..Ty::tags(ty::THREAD)
        }
    }

    /// What a coroutine of the program's is given when it begins: anything if strangers can get at it.
    pub(super) fn given_to_bodies(&mut self) -> Ty {
        let resumed = self.strangers.as_ref().map(|s| s.resumed);
        self.given_as(resumed)
    }

    /// What one is given that waits in the function being walked. Where the call of `coroutine.yield` is in sight,
    /// compiled code goes by what the program gives, and the runtime looks at what others do; it does not where the
    /// library or a value stands in between.
    pub(super) fn given_to_waiting(&mut self) -> Ty {
        let Some(strangers) = &mut self.strangers else {
            return self.read(self.into);
        };
        if !std::mem::take(&mut strangers.waits_in_sight) {
            return self
                .read(self.into)
                .or(&self.anything().unwrap_or_default());
        }
        let loc = match strangers.waiting.get(&self.cur) {
            Some(loc) => *loc,
            None => self.new_loc(),
        };
        if let Some(strangers) = &mut self.strangers {
            strangers.waiting.insert(self.cur, loc);
        }
        self.given_as(Some(loc))
    }

    /// What the program itself gives coroutines, and anything besides if `resumed` says that strangers do.
    fn given_as(&mut self, resumed: Option<LocId>) -> Ty {
        let given = self.read(self.into);
        match self.anything() {
            Some(any) if resumed.is_some_and(|loc| !self.read(loc).is_bottom()) => given.or(&any),
            _ => given,
        }
    }

    /// Walks a call of `coroutine.yield` that is in sight.
    pub(super) fn waiting_in_sight<T>(&mut self, walk: impl FnOnce(&mut Self) -> T) -> T {
        if let Some(strangers) = &mut self.strangers {
            strangers.waits_in_sight = true;
        }
        let given = walk(self);
        if let Some(strangers) = &mut self.strangers {
            strangers.waits_in_sight = false;
        }
        given
    }

    /// Whether strangers may resume a coroutine that waits in a function.
    pub fn is_resumed_by_strangers(&self, f: FuncId) -> bool {
        let loc = self.strangers.as_ref().and_then(|s| s.waiting.get(&f));
        loc.is_some_and(|loc| !self.locs[*loc].ty.is_bottom())
    }

    /// Finds the functions in which a coroutine may wait that strangers resume: what runs in one that they made, of a
    /// function they know, or in one of the program's that they can get at. True if there are more than before.
    fn find_resumed(&mut self) -> bool {
        let Some(strangers) = self.strangers.as_ref().filter(|s| !s.waiting.is_empty()) else {
            return false;
        };
        let known = strangers.known.iter().filter(|o| **o >= FUNCTION);
        let mut next: Vec<FuncId> = known.map(|o| (o - FUNCTION) as FuncId).collect();
        if !self.locs[strangers.resumed].ty.is_bottom() {
            next.extend(&self.bodies);
        }
        let mut callees: Vec<Vec<FuncId>> = vec![Vec::new(); self.infos.len()];
        for (f, info) in self.infos.iter().enumerate() {
            // What a coroutine is made of runs in that one, not in this.
            let here = (info.callers.iter()).filter(|caller| {
                !strangers.creations.contains(&caller.site) || caller.func == self.anyone
            });
            here.for_each(|caller| callees[caller.func].push(f));
        }
        let mut found = vec![false; self.infos.len()];
        while let Some(f) = next.pop() {
            if !std::mem::replace(&mut found[f], true) {
                next.append(&mut callees[f]);
            }
        }
        let mut waiting: Vec<LocId> = (strangers.waiting.iter())
            .filter(|(f, _)| found[**f])
            .map(|(_, loc)| *loc)
            .collect();
        waiting.sort_unstable();
        let before = self.grown;
        for loc in waiting {
            self.vary((self.locs[loc].age, loc), &Ty::bool(true));
        }
        self.grown > before
    }

    /// Walks a call whose errors are caught, and tells whether it may raise one of theirs.
    pub(super) fn raising<T>(&mut self, walk: impl FnOnce(&mut Self) -> T) -> (T, bool) {
        let around = self.strangers.as_mut().map(|strangers| {
            let raises = std::mem::take(&mut strangers.raises);
            (raises, std::mem::replace(&mut strangers.protects, true))
        });
        let given = walk(self);
        let (Some(strangers), Some((raised, protected))) = (&mut self.strangers, around) else {
            return (given, false);
        };
        strangers.protects = protected;
        (given, std::mem::replace(&mut strangers.raises, raised))
    }

    /// What a protected call may catch: errors of the program and the library, or any.
    pub(super) fn caught(&mut self, theirs: bool) -> Ty {
        match self.anything().filter(|_| theirs) {
            Some(any) => any,
            None => self.read(self.thrown),
        }
    }

    /// Calls what may be a stranger's function, and what else a value may be. None if it can be none of theirs.
    pub(super) fn call_strange(
        &mut self,
        callee: &Ty,
        args: &Many,
        site: usize,
        escapes: bool,
    ) -> Option<Many> {
        if !self.may_be_strange(callee) {
            return None;
        }
        let known = self.familiar(callee);
        let mut given = self.call_stranger(args, site);
        if !known.is_bottom() {
            self.tolerating += 1;
            given.join(&self.call(&known, args, site, escapes));
            self.tolerating -= 1;
        }
        Some(given)
    }

    /// The tables and functions of the program itself among some values.
    fn familiar(&mut self, ty: &Ty) -> Ty {
        let Some(objs) = &ty.objs else {
            return Ty::BOTTOM;
        };
        let id = objs.id();
        if let Some(known) = self.strangers.as_ref().and_then(|s| s.familiar.get(&id)) {
            return known.clone();
        }
        let result = if !self.may_be_strange(ty) {
            ty.keep(ty::TABLE | ty::FUNC)
        } else {
            let left = objs.iter().filter(|o| !self.is_strangers(*o));
            Ty::of_set(Set::of(left.collect()))
        };
        if let Some(strangers) = &mut self.strangers {
            strangers.familiar.insert(id, result.clone());
        }
        result
    }

    /// Notes that the call being walked asks for what only a run can tell. False in a program without strangers, where
    /// that is an error.
    pub(super) fn leave_to_the_run(&mut self) -> bool {
        match &mut self.strangers {
            Some(strangers) => {
                strangers.asks = true;
                true
            }
            None => false,
        }
    }

    /// Walks the call that a protected one makes of `function`.
    pub(super) fn trying(&mut self, function: &Ty, walk: impl FnOnce(&mut Self) -> Many) -> Many {
        if let Some(strangers) = &mut self.strangers {
            strangers.tries = function.sole() == Some(builtin("_G", "require"));
        }
        let given = walk(self);
        self.is_tried();
        given
    }

    /// Whether the call of `require` being walked is one that a protected call makes: asked once.
    pub(super) fn is_tried(&mut self) -> bool {
        let strangers = self.strangers.as_mut();
        strangers.is_some_and(|strangers| std::mem::take(&mut strangers.tries))
    }

    /// The program tries a module that is not there, and can do without. Whoever runs it may have that module after all:
    /// the library then stores it in `package.loaded`, so the code that found nothing there is not compiled for that.
    pub(super) fn miss_module(&mut self, site: usize) {
        self.touch(site);
        self.raise();
    }

    /// Whether the program is compiled with a file that it may ask for, as far as the beginning of its name tells. Once
    /// there is no room for one there is none for any other.
    pub(super) fn may_guess(&mut self, name: &str, is_module: bool) -> bool {
        let known = Name::from(name.as_bytes());
        match &self.strangers {
            None => return true,
            Some(strangers) if strangers.guessed.contains(&known) => return true,
            Some(strangers) if strangers.is_full => return false,
            Some(_) => {}
        }
        let source = match is_module {
            true => self.resolver.module(name),
            false => self.resolver.file(name),
        };
        let Some(strangers) = &mut self.strangers else {
            return true;
        };
        let text = strangers.guessed_text + source.map_or(0, |source| source.text.len());
        strangers.is_full = strangers.guessed.len() == GUESSES || text > GUESSED_TEXT;
        if !strangers.is_full {
            strangers.guessed_text = text;
            strangers.guessed.insert(known);
        }
        !strangers.is_full
    }

    /// Notes a function that a loader makes of a source in sight.
    pub(super) fn note_known_source(&mut self, site: usize, f: FuncId) {
        if let Some(strangers) = &mut self.strangers
            && strangers.loaded.entry(site).or_default().insert(f)
        {
            self.turn();
        }
    }

    /// What a loader gives that may be given any source: also what was in sight before. What that does may be why any
    /// other source gets there.
    pub(super) fn known_sources(&self, site: usize) -> Many {
        let loaded = self.strangers.as_ref().and_then(|s| s.loaded.get(&site));
        let objs: Vec<Obj> = loaded
            .into_iter()
            .flatten()
            .map(|f| FUNCTION + *f as Obj)
            .collect();
        Many::one(Ty::of_set(Set::of(objs)))
    }

    /// Walks a call that may ask for something only a run can tell: then it gives anything besides, or code nobody knows
    /// if that is all `function` ever gives.
    pub(super) fn telling(
        &mut self,
        function: Option<Obj>,
        args: &Many,
        site: usize,
        walk: impl FnOnce(&mut Self) -> Option<Many>,
    ) -> Option<Many> {
        let Some(strangers) = &mut self.strangers else {
            return walk(self);
        };
        let around = std::mem::take(&mut strangers.asks);
        let given = walk(self);
        let asks = match &mut self.strangers {
            Some(strangers) => std::mem::replace(&mut strangers.asks, around),
            None => false,
        };
        if !asks {
            return given;
        }
        self.visit(Visit::Untold, site);
        // To have a text made a function runs none of it. A function that reads one may be anybody's.
        let loads = function.is_some_and(gives_code) && !args.get(0).has(ty::FUNC);
        let mut any = match loads {
            true => {
                self.collects.insert(site);
                self.visit(Visit::HostCall, site);
                Many {
                    vals: vec![Ty::obj(HOST).or(&Ty::NIL), Ty::STR],
                    min: 1,
                    rest: None,
                }
            }
            false => self.call_stranger(args, site),
        };
        any.join(&given.unwrap_or_default());
        Some(any)
    }

    // --- what they can get at -------------------------------------------------------------------------------

    /// Follows everything strangers can get at from what they have: the globals and all the library, what the program
    /// hands them, what it raises, what goes in and out of coroutines, the metatables of userdata and of what buffers
    /// decode, and what leads from there to more. True if that is more than before.
    fn find_known(&mut self) -> bool {
        let Some(strangers) = &self.strangers else {
            return false;
        };
        let mut known = strangers.known.clone();
        let mut next: Vec<Obj> = strangers
            .handed
            .iter()
            .flat_map(|set| set.iter().take_while(|o| *o < BUILTIN))
            .collect();
        next.extend((GLOBALS..lib::TABLES).map(|c| c as Obj));
        let none = &self.classes[0];
        let mut resumes = false;
        // Most places hold one of a few large sets: follow each interned set once.
        let mut sets: HashSet<u32> = HashSet::default();
        let mut met: HashSet<Obj> = HashSet::default();
        let wrap = builtin("", "wrap");
        #[cfg(test)]
        let mut followed = 0usize;
        let mut follow = |ty: &Ty, next: &mut Vec<Obj>, met: &HashSet<Obj>, resumes: &mut bool| {
            *resumes |= ty.own_thread;
            if let Some(set) = &ty.objs
                && sets.insert(set.id())
            {
                #[cfg(test)]
                {
                    followed += 1;
                }
                *resumes |= set.contains(wrap);
                next.extend(
                    set.iter()
                        .take_while(|o| *o < BUILTIN)
                        .filter(|o| !met.contains(o)),
                );
            }
        };
        for loc in [self.thrown, self.into, self.out, none.meta, none.other] {
            follow(&self.locs[loc].ty, &mut next, &met, &mut resumes);
        }
        next.extend(known.iter());
        while let Some(o) = next.pop() {
            let o = match o {
                BUILTIN.. => continue,
                FUNCTION.. => o,
                _ => self.class(o as ClassId) as Obj,
            };
            if met.insert(o) {
                for loc in self.leading_from(o) {
                    follow(&self.locs[loc].ty, &mut next, &met, &mut resumes);
                }
            }
        }
        #[cfg(test)]
        {
            self.trial.known_sets += followed;
        }
        known.extend(
            met.into_iter()
                .filter(|o| *o >= FUNCTION || !self.is_strange(*o as ClassId)),
        );
        let Some(strangers) = &mut self.strangers else {
            return false;
        };
        let more = known.len() > strangers.known.len();
        strangers.known = known;
        let (resumed, before) = (strangers.resumed, self.grown);
        if resumes {
            self.vary((self.locs[resumed].age, resumed), &Ty::bool(true));
        }
        more || self.grown > before
    }

    /// The places whose values a table or a function leads to.
    fn leading_from(&self, o: Obj) -> Vec<LocId> {
        if o < FUNCTION {
            return self.places_of(o as ClassId);
        }
        let f = (o - FUNCTION) as FuncId;
        let info = &self.infos[f];
        let mut places = info.results.clone();
        places.extend([info.rest, info.env]);
        if !info.reached {
            // The program never calls it: what it does with its variables nobody followed.
            let mut vars = Vec::new();
            self.mentioned(&self.hir.funcs[f].body, &mut vars);
            places.extend(vars.into_iter().map(|var| self.vars[var]));
        }
        places
    }

    /// All places of a class.
    pub fn places_of(&self, c: ClassId) -> Vec<LocId> {
        let class = &self.classes[c];
        let own = [
            class.elem,
            class.named,
            class.other,
            class.all,
            class.keys,
            class.meta,
        ];
        let fields = class.fields.iter().map(|(_, loc)| *loc);
        own.into_iter().chain(fields).collect()
    }

    /// The variables a block names, in the functions inside it, too.
    pub fn mentioned(&self, block: &Block, vars: &mut Vec<VarId>) {
        fn expr(flow: &Flow<'_>, e: &Expr, vars: &mut Vec<VarId>) {
            match &e.kind {
                Kind::Var(var) => vars.push(*var),
                Kind::Func(f) => flow.mentioned(&flow.hir.funcs[*f].body, vars),
                _ => {}
            }
            e.children(&mut |child| expr(flow, child, vars));
        }
        for statement in &block.statements {
            statement.parts(&mut |part| match part {
                Part::Expr(e) => expr(self, e, vars),
                Part::Block(b) => self.mentioned(b, vars),
            });
        }
    }

    // --- facts that bear a store ----------------------------------------------------------------------------

    /// Once the program by itself is known: gives the places strangers can get at types that bear what such code is
    /// likely to store, and follows what comes of that.
    pub(super) fn face_strangers(&mut self) {
        if self.strangers.is_none() {
            return;
        }
        for loc in &mut self.locs {
            loc.growths = 0;
            loc.readers.clear();
        }
        for class in &mut self.classes {
            class.needs_meta = false;
        }
        self.through_anyone.clear();
        // What runs once, and when, is found again: wider types may lead to more calls.
        self.order = Order::default();
        self.calls.clear();
        for (f, info) in self.infos.iter_mut().enumerate() {
            info.callers.clear();
            info.once = f == self.main;
        }
        let mut whole = true;
        loop {
            if whole {
                for f in 0..self.infos.len() {
                    if self.infos[f].reached {
                        self.enqueue(f);
                    }
                }
            }
            self.drain();
            if !(self.find_known() | self.widen_known() | self.find_resumed()) {
                if whole {
                    break;
                }
                whole = true;
            } else {
                whole = false;
            }
        }
        self.name_callers();
    }

    /// Forgets what earlier passes took the expressions of functions for that the last one never got to. Strangers may
    /// get there, and what the evaluator makes then is of no class that anything is known of.
    pub(super) fn forget_unreached(&mut self) {
        fn expr(e: &Expr, ids: &mut Vec<usize>) {
            ids.push(e.id);
            e.children(&mut |child| expr(child, ids));
        }
        fn block(body: &Block, ids: &mut Vec<usize>) {
            for statement in &body.statements {
                if let Stat::GenericFor { step, .. } = statement {
                    ids.push(*step);
                }
                statement.parts(&mut |part| match part {
                    Part::Expr(e) => expr(e, ids),
                    Part::Block(b) => block(b, ids),
                });
            }
        }
        if self.strangers.is_none() {
            return;
        }
        let mut ids = Vec::new();
        for (func, _) in (self.hir.funcs.iter().zip(&self.infos)).filter(|(_, info)| !info.reached)
        {
            block(&func.body, &mut ids);
        }
        for id in ids {
            self.types[id] = Ty::BOTTOM;
            self.many.remove(&id);
            self.callees.remove(&id);
            self.class_of.remove(&id);
        }
    }

    /// True if some place has a wider type than before.
    fn widen_known(&mut self) -> bool {
        let Some(strangers) = &self.strangers else {
            return false;
        };
        let known: Vec<Obj> = strangers.known.iter().copied().collect();
        let before = self.grown;
        let mut counts_grew = false;
        for o in &known {
            let places = match *o {
                FUNCTION.. => {
                    let f = (o - FUNCTION) as FuncId;
                    counts_grew |= self.hir.funcs[f].vararg && self.take_any_number(f);
                    let params = &self.hir.funcs[f].params;
                    let params = params.iter().map(|param| self.vars[*param]);
                    let places: Vec<LocId> = params.chain([self.infos[f].extra]).collect();
                    if let Some(strangers) = &mut self.strangers {
                        strangers.plural.extend(&places);
                    }
                    places
                }
                c => {
                    // The keys are those of the program: what others may add is found where the program lists them.
                    let keys = self.classes[c as ClassId].keys;
                    let mut places = self.places_of(c as ClassId);
                    places.retain(|loc| *loc != keys);
                    let class = &self.classes[c as ClassId];
                    let shared = [class.elem, class.other, class.all];
                    if let Some(strangers) = &mut self.strangers {
                        strangers.plural.extend(&shared);
                    }
                    places
                }
            };
            for loc in places {
                self.widen_place(loc);
            }
        }
        let set = self
            .strangers
            .as_ref()
            .map(|s| self.set_by_others(&s.known));
        for var in set.unwrap_or_default() {
            let loc = self.vars[var];
            if let Some(strangers) = &mut self.strangers {
                strangers.plural.insert(loc);
            }
            self.widen_place(loc);
        }
        self.join_fields(&known);
        self.find_varying();
        counts_grew || self.grown > before
    }

    /// Whoever calls a function may give it fewer values than the program ever does, or more. And anything if the program
    /// gives it none. True if that is new.
    fn take_any_number(&mut self, f: FuncId) -> bool {
        let info = &mut self.infos[f];
        let (extra, before) = (info.extra, (info.extra_min, info.extra_max));
        (info.extra_min, info.extra_max) = (0, usize::MAX);
        if info.reached
            && !self.locs[extra].ty.has(!NIL)
            && let Some(any) = self.anything()
        {
            self.vary((self.locs[extra].age, extra), &any);
        }
        let is_new = before != (0, usize::MAX);
        if is_new {
            self.turn();
            self.enqueue(f);
        }
        is_new
    }

    fn widen_place(&mut self, loc: LocId) {
        if let Some(strangers) = &mut self.strangers {
            strangers.wide.insert(loc);
        }
        let ty = self.locs[loc].ty.clone();
        self.join(loc, &ty);
    }

    /// What is under every name of a class includes what became of its fields.
    pub(super) fn join_fields(&mut self, known: &[Obj]) {
        for c in known.iter().filter(|o| **o < FUNCTION) {
            let class = &self.classes[*c as ClassId];
            let all = class.all;
            for (_, loc) in class.fields.clone() {
                let ty = self.locs[loc].ty.clone();
                self.join(all, &ty);
            }
        }
    }

    /// The same at the end of a pass that found every place anew.
    pub(super) fn widen_again(&mut self) {
        let Some(strangers) = &self.strangers else {
            return;
        };
        let known: Vec<Obj> = strangers.known.iter().copied().collect();
        let mut wide: Vec<LocId> = strangers.wide.iter().copied().collect();
        wide.sort_unstable();
        for loc in wide {
            let ty = self.locs[loc].ty.clone();
            self.join(loc, &ty);
        }
        self.join_fields(&known);
    }

    /// What a place holds when it is one strangers can get at.
    pub(super) fn widened(&self, loc: LocId, ty: &Ty) -> Option<Ty> {
        let strangers = self.strangers.as_ref()?;
        if !strangers.wide.contains(&loc) {
            return None;
        }
        let place = &self.locs[loc];
        let writes = match strangers.plural.contains(&loc) {
            true => u8::MAX,
            false => place.writes,
        };
        if place.ty.covers(ty) {
            return Some(in_common(&place.ty, writes));
        }
        Some(in_common(&place.ty.clone().or(ty), writes))
    }

    /// Whether strangers can get at a place.
    pub(super) fn is_wide(&self, loc: LocId) -> bool {
        self.strangers
            .as_ref()
            .is_some_and(|s| s.wide.contains(&loc))
    }

    // --- places that vary -----------------------------------------------------------------------------------

    /// Finds the places strangers are likely to change: those the program's author names, globals that the program calls
    /// and never sets, and what it asks for in vain.
    fn find_varying(&mut self) {
        let Some(any) = self.anything() else {
            return;
        };
        let mut found = Varying::new();
        let named = self.named_by_author().into_iter();
        for loc in named.chain(self.called_in_vain()) {
            found.insert((self.locs[loc].age, loc), any.clone());
        }
        if let Some(strangers) = &self.strangers {
            self.find_unset(&strangers.known, &any, &mut found);
        }
        for (place, ty) in found {
            self.vary(place, &ty);
        }
    }

    /// Notes that a place may hold what strangers store there.
    fn vary(&mut self, place: (Age, LocId), ty: &Ty) {
        let Some(strangers) = &mut self.strangers else {
            return;
        };
        if strangers.varying.entry(place).or_default().join(ty) {
            self.join(place.1, ty);
        }
    }

    /// The same of a place that takes over what another one held.
    pub(super) fn vary_like(&mut self, from: (Age, LocId), to: LocId) {
        let varying = self.strangers.as_ref().and_then(|s| s.varying.get(&from));
        if let Some(ty) = varying.cloned() {
            self.vary((self.locs[to].age, to), &ty);
        }
    }

    /// The places the program's author says strangers change.
    fn named_by_author(&mut self) -> BTreeSet<LocId> {
        let mut found = BTreeSet::new();
        let names = self.strangers.iter().flat_map(|s| s.varies.clone());
        for path in names.collect::<Vec<_>>() {
            let mut classes = vec![GLOBALS];
            let mut parts = path.split(|b| *b == b'.').peekable();
            while let Some(part) = parts.next() {
                let mut held = Ty::BOTTOM;
                if classes == [lib::LOADED.at()] {
                    // The name of a module may have dots of its own. One that turns up may be loaded or preloaded.
                    let rest: Vec<&[u8]> = [part].into_iter().chain(parts.by_ref()).collect();
                    let name = Name::from(rest.join(&b'.'));
                    found.extend(
                        [lib::LOADED, lib::PRELOAD].map(|table| self.field(table.at(), &name)),
                    );
                    break;
                }
                for c in std::mem::take(&mut classes) {
                    let loc = self.field(c, &Name::from(part));
                    held.join(&self.locs[loc].ty);
                    if parts.peek().is_none() {
                        found.insert(loc);
                    }
                }
                let known = self.familiar(&held);
                classes = self.classes_of(&known);
            }
        }
        found
    }

    /// The places of the globals that the program calls and nobody sets.
    fn called_in_vain(&mut self) -> BTreeSet<LocId> {
        let mut called = BTreeSet::new();
        for (f, func) in self.hir.funcs.iter().enumerate() {
            if self.infos[f].reached {
                called_globals(&func.body, &mut called);
            }
        }
        let mut found = BTreeSet::new();
        for name in called {
            let loc = self.field(GLOBALS, &name);
            if self.locs[loc].ty.is_bottom() {
                found.insert(loc);
            }
        }
        found
    }

    /// Calls what they are known to call, with anything: a host's chunks and hooks, and the functions in places that
    /// vary.
    pub(super) fn let_strangers_call(
        &mut self,
        chunks: &[(FuncId, Option<ClassId>)],
        takes: &[String],
    ) {
        let Some(any) = self.anything() else {
            return;
        };
        if self.is_hosted() {
            // The host is given what the main chunk returns.
            let given = self.results(self.main).unwrap_or_default();
            for ty in given.vals.iter().chain(&given.rest) {
                self.hand_over(ty);
            }
        }
        for (f, globals) in chunks {
            let globals = globals.unwrap_or(GLOBALS);
            self.join(self.infos[*f].env, &Ty::obj(globals as Obj));
            // The host has the chunk itself, and with it what it returns and its globals.
            self.hand_over(&Ty::obj(FUNCTION + *f as Obj));
            self.call_from_outside(*f, &any);
        }
        let globals = chunks.iter().filter_map(|(_, globals)| *globals);
        let globals: Vec<ClassId> = globals.chain([GLOBALS]).collect();
        for name in takes {
            for table in &globals {
                let loc = self.field(*table, &Name::from(name.as_bytes()));
                for f in self.read(loc).each_function().take_while(|f| *f < BUILTIN) {
                    self.call_from_outside((f - FUNCTION) as FuncId, &any);
                }
            }
        }
        for (loc, _) in self.varying_places() {
            for f in self.read(loc).each_function().take_while(|f| *f < BUILTIN) {
                self.call_from_outside((f - FUNCTION) as FuncId, &any);
            }
        }
    }

    /// Calls a function as anybody may, any number of times.
    pub(super) fn call_from_outside(&mut self, f: FuncId, any: &Ty) {
        self.loops += 1;
        self.call_function(f, &Many::any(any.clone()), usize::MAX, true);
        self.loops -= 1;
    }
}

/// The names of globals a block calls.
fn called_globals(block: &Block, out: &mut BTreeSet<Name>) {
    fn expr(e: &Expr, out: &mut BTreeSet<Name>) {
        if let Kind::Call(callee, _) = &e.kind
            && let Kind::Global(name) = &callee.kind
        {
            out.insert(name.clone());
        }
        e.children(&mut |child| expr(child, out));
    }
    for statement in &block.statements {
        statement.parts(&mut |part| match part {
            Part::Expr(e) => expr(e, out),
            Part::Block(b) => called_globals(b, out),
        });
    }
}

/// What the values of a place that is written at so many places have in common: one value, if that is all there ever is;
/// else their kinds, and of whole numbers that they are whole, and not negative if none is.
fn in_common(ty: &Ty, writes: u8) -> Ty {
    let once = writes <= 1;
    let mut wide = ty.clone();
    if ty.has(ty::BOOL) && !(once && (ty.only(ty::TRUE) || ty.only(ty::FALSE))) {
        wide.tags |= ty::BOOL;
    }
    if ty.has(STR) && !(once && ty.one_string().is_some()) {
        wide.strs = None;
        wide.stems = wide.stems.filter(|_| wide.unsure);
    }
    if ty.has(NUM) && !(once && ty.only(NUM) && ty.num.constant().is_some()) {
        wide.num = ty.num.kind();
    }
    wide
}

#[cfg(test)]
mod tests {
    use super::super::super::ty::Num;
    use super::*;

    const WHOLE: f64 = 2_147_483_647.0;

    #[test]
    fn a_place_written_once_keeps_its_value_and_others_what_their_values_have_in_common() {
        let five = Ty::num(Num::of(5.0));
        assert_eq!(in_common(&five, 1), five);
        assert_eq!(in_common(&five, 2), Ty::int(0.0, WHOLE));
        let below = Ty::int(-3.0, 70_000.0);
        assert_eq!(in_common(&below, 1), Ty::int(-WHOLE, WHOLE));
        let half = Ty::num(Num::of(0.5)).or(&five);
        assert_eq!(in_common(&half, 2), Ty::num(Num::ANY));
        let word = Ty::string(&Name::from(&b"fast"[..]));
        assert_eq!(in_common(&word, 1), word);
        assert_eq!(in_common(&word, 2), Ty::STR);
        assert_eq!(in_common(&Ty::bool(true), 2), Ty::BOOL);
        assert_eq!(in_common(&Ty::bool(true), 1), Ty::bool(true));
    }

    #[test]
    fn a_number_that_was_counted_stays_one() {
        let mut counter = Ty::int(0.0, 6.0);
        counter.widen(Num::int(0.0, 5.0));
        assert!(counter.num.far);
        assert_eq!(in_common(&counter, 2), counter);
    }

    #[test]
    fn familiar_and_known_sources_intern_at_most_one_set_on_large_inputs() {
        use super::super::super::Folders;
        use super::super::super::hir::Hir;

        Set::forget();
        let mut hir = Hir::default();
        let main = hir.add_chunk(b"return 1", b"=main").expect("parse");
        let mut folders = Folders::default();
        let mut flow = Flow::new(hir, main, &mut folders);
        flow.meet_strangers(&[], false);
        let strange_class = flow.strangers.as_ref().expect("strangers").class as Obj;

        const N: usize = 512;
        let mut raw = Vec::with_capacity(N + 2);
        let mut expected_familiar = Vec::with_capacity(N);
        for i in 0..N {
            let obj = FUNCTION + i as Obj;
            raw.push(obj);
            expected_familiar.push(obj);
        }
        raw.push(strange_class);
        raw.push(HOST);
        let mixed = Ty::objs(raw).or(&Ty::STR);

        let before_familiar = Set::count();
        let got = flow.familiar(&mixed);
        let added_familiar = Set::count() - before_familiar;
        assert_eq!(got.objects(), &expected_familiar[..]);
        assert!(got.only(ty::FUNC));
        assert!(
            added_familiar <= 1,
            "familiar must intern at most 1 Set for N={N}, interned {added_familiar}"
        );

        // No strange objects: fast path interns 0 additional sets.
        let before_clean = Set::count();
        let clean = flow.familiar(&got);
        assert_eq!(Set::count() - before_clean, 0);
        assert_eq!(clean, got);

        for f in 0..N {
            flow.note_known_source(0, f);
        }
        let before_sources = Set::count();
        let sources = flow.known_sources(0);
        let added_sources = Set::count() - before_sources;
        assert_eq!(sources.get(0).objects(), &expected_familiar[..]);
        assert!(
            added_sources <= 1,
            "known_sources must intern at most 1 Set for N={N}, interned {added_sources}"
        );
    }
}
