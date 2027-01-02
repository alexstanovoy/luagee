//! Whole-program types: every function is walked until no place in the program holds a new kind of value.
//!
//! A *place* is a variable, a field of a class of tables, a parameter or a result; its type is the union of everything
//! ever stored there. A *class* is the tables one constructor makes. The program is closed, so the union is exact
//! enough to call functions directly and to keep numbers unboxed, and no guess is ever checked at run time only to be
//! thrown away: where a type is a union, the code for each part is there.
//!
//! The ascending pass widens growing ranges to reach a fixpoint; descending passes then recompute every place from the
//! types found, with what the first pass learned about the order in which run-once code executes. Later ones only walk the
//! functions that something changed for; see [`replay`].

mod builtins;
pub(crate) use builtins::hir_is_frame_blind;
pub use builtins::source_texts;
pub mod host;
mod order;
mod replay;
mod rounds;
mod strangers;
#[cfg(test)]
mod tests;
mod unset;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::ops::{Add, Div, Mul, Sub};
use std::rc::Rc;

use super::Resolver;
use super::hir::{BinOp, Block, Expr, Field, FuncId, Hir, Kind, Name, Stat, VarId};
use super::map::{Distinct, HashMap, HashSet};
use super::set::Set;
use super::ty::{self, BUILTIN, FUNC, FUNCTION, HOST, NIL, NUM, Num, Obj, STR, TABLE, Ty};
use crate::rt::lib;
pub use replay::Repetition;
use replay::{Deed, Mark, Question, Replay, Rewrite, Visit, short};

/// Functions waiting to be walked, popping the one walked least so far (and lowest id on ties).
#[derive(Default)]
struct Worklist {
    heap: BinaryHeap<Reverse<(u32, FuncId)>>,
    times: Vec<u32>,
}

impl Worklist {
    fn push(&mut self, f: FuncId) {
        if self.times.len() <= f {
            self.times.resize(f + 1, 0);
        }
        self.heap.push(Reverse((self.times[f], f)));
    }

    fn pop(&mut self) -> Option<FuncId> {
        let Reverse((_, f)) = self.heap.pop()?;
        self.times[f] += 1;
        Some(f)
    }
}

pub type LocId = usize;
pub type ClassId = usize;

/// The class of the globals' table: classes of the runtime's own tables have those tables' indexes.
pub const GLOBALS: ClassId = 1;
/// A place with more classes than this has those of plain data united, once all is known of them; with more than
/// `CROWD`, at once.
const CLASSES: usize = 24;
const CROWD: usize = 64;
/// A place with more classes left than this has them all united.
const OBJECTS: usize = 32;
/// The most kinds of records kept apart in such a place.
const SHAPES: usize = 8;
/// What can be indexed, and what can be called: anything else is an error.
const INDEXED: u16 = TABLE | STR | ty::USER;
const CALLED: u16 = INDEXED | FUNC;
/// Results followed one by one.
pub const RESULTS: usize = 12;
/// The most descending passes: each lets what the last one learned reach one step further.
const PASSES: usize = 8;
/// Growth steps of a range before it is widened.
const GROWTHS: u8 = 6;
/// Walks for each function, on average, that are more than any program takes: ten are many.
const WALKS: usize = 1000;
/// Library functions one call can reach that are followed one by one, and how deep they may call one another.
const FOLLOWED: usize = 8;
const FEW: usize = 4;
/// How many strings a concatenation of known ones may give before they count as unknown.
const JOINED: usize = 8;
const NESTED: u32 = 8;

/// The places [`Flow::new`] makes first. They outlive every class.
const LASTING: [LocId; 4] = [0, 1, 2, 3];

/// When a place was made. The numbers of places are given out again, so nothing goes by their order.
type Age = u32;

/// A place values are stored.
#[derive(Default)]
pub struct Loc {
    pub ty: Ty,
    age: Age,
    readers: Vec<FuncId>,
    /// The walk that read it last: its function is among the readers, or a descending pass has it in the walk's record.
    read_in: usize,
    growths: u8,
    /// Where it is written, by expression number; `writes` counts the different places, up to 2.
    pub writes: u8,
    pub write: usize,
    /// Whether this field has been recorded in its owning class's `write_order`.
    in_write_order: bool,
    /// Nothing has this place: it is among [`Spare::free`].
    is_free: bool,
}

impl Loc {
    pub fn is_unread(&self) -> bool {
        self.readers.is_empty()
    }

    /// Whether nobody has stored anything there or asked for it.
    fn is_blank(&self) -> bool {
        self.ty.is_bottom() && self.is_unread() && self.writes == 0
    }
}

/// Places that nothing is stored in any more: those of classes that were united with others.
#[derive(Default)]
struct Spare {
    /// The walk under way may still know these.
    retired: Vec<LocId>,
    /// Nobody does these: [`Flow::new_loc`] gives them out again.
    free: Vec<LocId>,
    /// How many places were ever made.
    made: Age,
    /// For tests: no place is ever freed.
    #[cfg(test)]
    hoards: bool,
}

/// What can have a metatable: tables of a class, strings, userdata.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Owner {
    Class(ClassId),
    String,
    User,
}

impl Owner {
    fn all(owners: &[Owner]) -> Ty {
        let mut tags = 0;
        let mut objs = Vec::new();
        for &owner in owners {
            match owner {
                Owner::Class(c) => objs.push(c as Obj),
                Owner::String => tags |= STR,
                Owner::User => tags |= ty::USER,
            }
        }
        let mut ty = Ty::of_set(Set::of(objs));
        ty.tags |= tags;
        ty
    }
}

/// The tables one constructor (or library call) makes.
#[derive(Default)]
pub struct Class {
    pub fields: Vec<(Name, LocId)>,
    index: HashMap<Name, LocId>,
    /// Values under numeric keys, under names that are not known, under objects and booleans, and under every key
    /// but numbers.
    pub elem: LocId,
    pub named: LocId,
    pub other: LocId,
    pub all: LocId,
    /// The keys that are neither numbers nor constant strings.
    pub keys: LocId,
    /// Its metatables.
    pub meta: LocId,
    /// Some code sees such a table before its metatable is set.
    pub bare: bool,
    /// The same as the walk of everything before this one found it, which this one goes by.
    was_bare: bool,
    /// Some lookup on this class relied on its metatable to exclude `nil` from the result.
    pub needs_meta: bool,
    /// Its keys are listed (`pairs`, `next`, a library function).
    pub listed: bool,
    /// Its length is taken, or a library function that may look at it takes the table.
    pub measured: bool,
    /// Its fields are written under names that are not known.
    pub dynamic: bool,
    /// Its fields are read or written under computed names, known or not.
    pub computed: bool,
    /// Fields its constructor sets.
    pub born: Rc<HashSet<Name>>,
    /// Fields in first-write order (used to seed canonical open-mode slot insertion order).
    pub write_order: Vec<Name>,
    /// Initial hash capacity (`0` if empty or differing across constructors) matching `Table::with_capacity(0, nrec)`.
    pub init_cap: u16,
    /// The library's own fields.
    given: HashMap<Name, Given>,
    /// At most one such table exists.
    pub once: bool,
    /// The table's fixed index at run time, for the library's.
    pub fixed: bool,
    /// The runtime makes its tables, not a constructor.
    pub foreign: bool,
    /// It stands for the classes of several constructors.
    shared: bool,
    pub ctor: Option<usize>,
    merged: Option<ClassId>,
    /// The descending walk that last went by what is known of it: that is in its record.
    read_in: usize,
}

/// A field a table has before the program runs.
struct Given {
    first: Ty,
    /// The place of what the program itself stores there.
    stored: LocId,
}

/// What a function returns and who calls it.
#[derive(Default)]
pub struct Info {
    pub reached: bool,
    pub results: Vec<LocId>,
    /// Results after the first [`RESULTS`].
    pub rest: LocId,
    /// How many values its returns give: at least, at most.
    pub min: usize,
    pub max: usize,
    returns: bool,
    /// The type of the arguments beyond its parameters, and how many there are: at least, at most.
    pub extra: LocId,
    pub extra_min: usize,
    pub extra_max: usize,
    pub env: LocId,
    /// `setfenv(1, ...)` in it gives the function itself.
    pub names_itself: bool,
    /// It asks for the globals of the function that calls it, or sets them; and which those are.
    pub asks_caller: bool,
    pub asked: Vec<FuncId>,
    /// Runs at most once.
    pub once: bool,
    /// A chunk that is run by more than one `require`.
    repeats: bool,
    /// Called through its value by the runtime or by code that does not know it alone.
    pub escapes: bool,
    pub callers: Vec<Caller>,
    old_callers: Vec<Caller>,
    ret_readers: Vec<FuncId>,
    ret_read_in: usize,
}

/// A call that reaches a function.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Caller {
    pub func: FuncId,
    /// The expression's number.
    pub site: usize,
    pub in_loop: bool,
    /// The code itself calls it, not a library function that may catch its errors.
    pub direct: bool,
    /// The call is in tail position, replacing the caller's frame.
    pub tail: bool,
    /// The call may be one of anybody's function: the code after it takes whatever comes of it, and the runtime asks each
    /// time how the function is to be run. So it is nothing to the caller if what the function relies on is not so.
    pub tolerant: bool,
}

/// The values of an expression list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Many {
    pub vals: Vec<Ty>,
    /// This many are always there.
    pub min: usize,
    /// Any number of more values.
    pub rest: Option<Ty>,
}

impl Many {
    pub fn one(ty: Ty) -> Many {
        Many {
            vals: vec![ty],
            min: 1,
            rest: None,
        }
    }

    pub fn none() -> Many {
        Many::default()
    }

    pub fn list(vals: Vec<Ty>) -> Many {
        Many {
            min: vals.len(),
            vals,
            rest: None,
        }
    }

    /// What a call gives of which none has returned yet.
    fn unreached() -> Many {
        Many::one(Ty::BOTTOM)
    }

    pub fn any(ty: Ty) -> Many {
        Many {
            vals: Vec::new(),
            min: 0,
            rest: Some(ty),
        }
    }

    /// The type of value `i` where nil stands for a missing one.
    pub fn get(&self, i: usize) -> Ty {
        let ty = match (self.vals.get(i), &self.rest) {
            (Some(ty), _) => ty.clone(),
            (None, Some(rest)) => rest.clone(),
            (None, None) => return Ty::NIL,
        };
        if i < self.min { ty } else { ty.or(&Ty::NIL) }
    }

    /// The values from `i` on.
    pub fn skip(&self, i: usize) -> Many {
        Many {
            vals: self.vals.get(i..).unwrap_or_default().to_vec(),
            min: self.min.saturating_sub(i),
            rest: self.rest.clone(),
        }
    }

    pub fn join(&mut self, o: &Many) {
        let min = self.min.min(o.min);
        for i in 0..self.vals.len().max(o.vals.len()) {
            let theirs = o.vals.get(i).or(o.rest.as_ref());
            match (self.vals.get_mut(i), theirs) {
                (Some(ty), Some(theirs)) => _ = ty.join(theirs),
                (None, Some(theirs)) => {
                    let ty = self.rest.clone().unwrap_or_default().or(theirs);
                    self.vals.push(ty);
                }
                _ => {}
            }
        }
        self.min = min;
        if let Some(rest) = &o.rest {
            self.rest = Some(self.rest.take().unwrap_or_default().or(rest));
        }
    }

    /// What any of several lists gives.
    fn either(lists: impl IntoIterator<Item = Many>) -> Many {
        let joined = lists.into_iter().reduce(|mut all, one| {
            all.join(&one);
            all
        });
        joined.unwrap_or_default()
    }

    /// Whether getting them never ends: some value that must be there has no type.
    pub fn diverges(&self) -> bool {
        self.vals.iter().take(self.min).any(Ty::is_bottom)
    }

    /// The exact number of values, when it is one number.
    pub fn exact(&self) -> Option<usize> {
        (self.min == self.vals.len() && self.rest.is_none()).then_some(self.min)
    }
}

/// What is known of the variables at a point of a function, beyond their places' types.
type Facts = Vec<(VarId, Ty)>;

/// The variables of `local ok, value = pcall(...)`: what each later one is when the first is true, and when it is not.
struct Outcome {
    ok: VarId,
    others: Vec<(VarId, [Ty; 2])>,
}

/// A loop over the pairs of some tables.
struct Listing {
    key: VarId,
    value: VarId,
    tables: Ty,
}

/// What cannot be compiled ahead of time.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Failure {
    /// In which function, and which expression of it.
    pub f: FuncId,
    pub site: usize,
    pub what: String,
    /// Not only because too little is known of some value.
    pub certain: bool,
}

pub struct Flow<'a> {
    pub hir: Hir,
    pub resolver: &'a mut dyn Resolver,
    pub locs: Vec<Loc>,
    pub vars: Vec<LocId>,
    pub classes: Vec<Class>,
    pub infos: Vec<Info>,
    /// The type of every expression, as last walked; a method call's callee is under the call's own number.
    pub types: Vec<Ty>,
    pub callees: HashMap<usize, Ty>,
    pub many: HashMap<usize, Many>,
    /// The join of what reads of each variable can see.
    pub seen: Vec<Ty>,
    class_of: HashMap<usize, ClassId>,
    /// The chunk each constant source or module path stands for.
    pub modules: HashMap<Name, FuncId>,
    pub sources: HashMap<(Name, Name), Result<FuncId, String>>,
    /// The files a `dofile` or `loadfile` may name, by the call.
    pub files: HashMap<usize, Vec<(Name, FuncId)>>,
    /// Setting a metatable here is part of making the table.
    births: HashSet<usize>,
    /// The constructor that is a call's first argument.
    first_args: HashMap<usize, usize>,
    /// What each `gmatch` finds: how many captures, and whether some are positions; None when not known.
    matches: HashMap<usize, Option<(usize, bool)>>,
    /// Functions coroutines start with.
    pub bodies: HashSet<FuncId>,
    /// The tables `module("a.b")` makes on the way to its own.
    packages: HashMap<(ClassId, Name), ClassId>,
    /// `require` is called through a value or a protected call.
    pub by_value: bool,
    /// The program asks for the calls it is in: for a traceback, or by level.
    pub traced: bool,
    /// An error may be about a caller of the function that raises it.
    pub blames_callers: bool,
    /// Where the library itself may suspend a coroutine; and where it may collect, or run code that no call leads to.
    pub yields: HashSet<usize>,
    pub collects: HashSet<usize>,
    pub failures: Distinct<Failure>,
    /// The calls its author says a program never gets to, and the numbers of those that were found.
    pub vouched: Vec<(String, u32)>,
    pub unreached: HashSet<usize>,
    pub outside: Option<host::Outside>,
    /// Code that nobody knows may run, too: what is found of the program by itself holds until such code changes it.
    pub strangers: Option<strangers::Strangers>,
    /// The types places had when this pass began: what a descending pass reads.
    old: Vec<Ty>,
    descending: bool,
    pub repetition: Repetition,
    replay: Replay,
    pub order: order::Order,
    queue: Worklist,
    /// Places with too many classes, the oldest first.
    crowded: BTreeSet<(Age, LocId)>,
    spare: Spare,
    #[cfg(test)]
    trial: tests::Trial,
    /// What sets of objects are now that some classes were united.
    renamed: HashMap<u32, Set>,
    united: bool,
    queued: Vec<bool>,
    pub main: FuncId,
    /// The callers each function is known to have.
    calls: HashSet<(FuncId, Caller)>,
    /// Where a function of the host may be called, by itself or as a metamethod.
    pub host_calls: HashSet<usize>,
    // The walk's own state.
    walks: usize,
    /// How often a place's type grew.
    grown: usize,
    cur: FuncId,
    facts: Facts,
    /// Loops around, labels included; the numbers of those that are loops by themselves.
    loops: u32,
    inside: Vec<usize>,
    /// What each loop's body makes of each variable from outside.
    carried: HashMap<(usize, VarId), LocId>,
    /// Steps of counters by their expressions, and by loops how often those go around.
    notes: HashMap<usize, LocId>,
    /// The protected calls whose outcomes are in variables that keep them.
    outcomes: Vec<Outcome>,
    /// What the last protected call gives when nothing fails, and the error when something does.
    pub(super) outcome: Option<(Many, Ty)>,
    /// The loops over pairs around, and variables that are only other names of others.
    listings: Vec<Listing>,
    aliases: HashMap<VarId, VarId>,
    /// Variables that hold `type(x)`, by the `x` it was asked of.
    kinds: HashMap<VarId, VarId>,
    /// Inside library functions that call back.
    within: u32,
    /// Inside calls of what may be anybody's function.
    tolerating: u32,
    /// The function that calls its first argument with the others, for all calls that are not followed one by one.
    pub(crate) anyone: FuncId,
    /// Where it does.
    pub(crate) anything: usize,
    /// Those that make such calls.
    pub(crate) through_anyone: BTreeSet<FuncId>,
    /// Raised values, and what coroutines pass in and out.
    thrown: LocId,
    into: LocId,
    out: LocId,
    /// Every function that may be running, once some code asks for them.
    running: LocId,
}

impl<'a> Flow<'a> {
    pub fn new(hir: Hir, main: FuncId, resolver: &'a mut dyn Resolver) -> Flow<'a> {
        Set::forget();
        let mut flow = Flow {
            hir,
            resolver,
            locs: Vec::new(),
            vars: Vec::new(),
            classes: Vec::new(),
            infos: Vec::new(),
            types: Vec::new(),
            callees: HashMap::default(),
            many: HashMap::default(),
            seen: Vec::new(),
            class_of: HashMap::default(),
            modules: HashMap::default(),
            sources: HashMap::default(),
            files: HashMap::default(),
            births: HashSet::default(),
            first_args: HashMap::default(),
            matches: HashMap::default(),
            bodies: HashSet::default(),
            packages: HashMap::default(),
            by_value: false,
            traced: false,
            blames_callers: false,
            yields: HashSet::default(),
            collects: HashSet::default(),
            failures: Distinct::default(),
            vouched: Vec::new(),
            unreached: HashSet::default(),
            outside: None,
            strangers: None,
            old: Vec::new(),
            descending: false,
            repetition: Repetition::default(),
            replay: Replay::default(),
            order: order::Order::default(),
            queue: Worklist::default(),
            crowded: BTreeSet::new(),
            spare: Spare::default(),
            #[cfg(test)]
            trial: tests::Trial::default(),
            renamed: HashMap::default(),
            united: false,
            queued: Vec::new(),
            main,
            calls: HashSet::default(),
            host_calls: HashSet::default(),
            walks: 0,
            grown: 0,
            cur: main,
            facts: Vec::new(),
            loops: 0,
            inside: Vec::new(),
            carried: HashMap::default(),
            notes: HashMap::default(),
            outcomes: Vec::new(),
            outcome: None,
            listings: Vec::new(),
            aliases: HashMap::default(),
            kinds: HashMap::default(),
            within: 0,
            tolerating: 0,
            anyone: 0,
            anything: 0,
            through_anyone: BTreeSet::new(),
            thrown: 0,
            into: 0,
            out: 0,
            running: 0,
        };
        flow.make_first();
        flow
    }

    /// Makes what is there whatever the program is.
    fn make_first(&mut self) {
        for place in LASTING {
            let loc = self.new_loc();
            debug_assert_eq!(loc, place);
        }
        [self.thrown, self.into, self.out, self.running] = LASTING;
        self.join(self.thrown, &Ty::STR);
        self.open_library();
        (self.anyone, self.anything) = self.hir.add_caller();
        self.adopt();
    }

    /// Walks the program until nothing changes, then a few times more to take back what widening gave away.
    pub fn run(&mut self) {
        self.reach(self.main);
        self.infos[self.main].once = true;
        self.pass_extra(self.main, &Many::any(Ty::STR));
        self.drain();
        // Not all that a walk looks at is a place, which would call it back: another walk of everything must find nothing.
        let mut before = 0;
        while before != self.size() {
            before = self.size();
            (0..self.infos.len())
                .filter(|f| self.infos[*f].reached)
                .collect::<Vec<_>>()
                .into_iter()
                .for_each(|f| self.enqueue(f));
            self.drain();
        }
        self.name_callers();
        self.refine();
        if self.strangers.is_some() {
            self.face_strangers();
            if !self.refine() {
                // What is found by only ever adding to it is true at any rate.
                self.face_strangers();
            }
        }
        self.order = order::Order::find(self);
        self.relax_own_globals_meta();
        self.forget_unreached();
        self.infos[self.anyone].reached = false;
        self.old = Vec::new();
        self.calls = HashSet::default();
        self.renamed = HashMap::default();
        for info in &mut self.infos {
            info.old_callers = Vec::new();
        }
    }

    /// Passes over the program that take back what widening gave away. False if the last one found more than it went by:
    /// what seems known may lead to a call of what is not, after which that seems known no more, and so on.
    fn refine(&mut self) -> bool {
        // What is refused gives nothing, so the code after it seems not to run, which may be what makes the next pass
        // refuse nothing. Such a program is only taken in a state that another pass leaves as it is.
        let mut refused = std::mem::take(&mut self.failures);
        self.forget_walks();
        let (mut passes, mut settled, mut holds) = (0, false, true);
        while !settled
            && passes
                < if refused.is_empty() && holds {
                    PASSES
                } else {
                    2 * PASSES
                }
        {
            passes += 1;
            let callers: Vec<usize> = self.infos.iter().map(|info| info.callers.len()).collect();
            let old_once: Vec<bool> = self.infos.iter().map(|info| info.once).collect();
            self.find_once();
            self.order = order::Order::find(self);
            self.descend();
            self.name_callers();
            let mut places = self.locs.iter().zip(&self.old);
            let callers_settled = self
                .infos
                .iter()
                .all(|info| info.callers == info.old_callers);
            settled = self.old.len() == self.locs.len()
                && places.all(|(place, old)| place.ty == *old)
                && callers_settled
                && self
                    .infos
                    .iter()
                    .zip(old_once)
                    .all(|(info, was)| info.once == was);
            holds = self.strangers.is_none() || settled || self.goes_by_enough(&callers);
            if !self.failures.is_empty() {
                refused.clone_from(&self.failures);
            }
        }
        self.forget_walks();
        if !settled && self.failures.is_empty() {
            self.failures = refused;
        }
        holds
    }

    /// Whether the pass just over found nothing that it did not go by itself: `callers` is how many each function had.
    fn goes_by_enough(&self, callers: &[usize]) -> bool {
        let within = |old: &Ty, new: &Ty| !old.clone().join(new);
        let mut places = self.locs.iter().zip(&self.old);
        let known = |(f, info): (usize, &Info)| {
            callers
                .get(f)
                .is_some_and(|count| info.callers.len() <= *count)
        };
        places.all(|(place, old)| within(old, &place.ty))
            && self.infos.iter().enumerate().all(known)
    }

    /// How much is known by now: it only grows.
    fn size(&self) -> usize {
        let flags = self.classes.iter().map(|c| {
            usize::from(c.bare)
                + usize::from(c.listed)
                + usize::from(c.dynamic)
                + usize::from(c.computed)
        });
        self.grown + self.classes.len() + flags.sum::<usize>()
    }

    /// What `anyone` calls is called by its callers, any number of times.
    ///
    /// Kept as an intermediate node in `info.callers` (rather than expanding the Cartesian product of
    /// `callers(anyone) x callees(anyone)`), while propagating `anyone`'s effects to its callers' sites.
    fn name_callers(&mut self) {
        self.infos[self.anyone]
            .callers
            .retain(|caller| caller.func != self.anyone);
        let callers = &self.infos[self.anyone].callers;
        let theirs = self.strangers.iter_mut().flat_map(|strangers| {
            [
                &mut strangers.sites,
                &mut strangers.meetings,
                &mut strangers.pauses,
            ]
        });
        let effects = [&mut self.yields, &mut self.collects];
        for effect in effects.into_iter().chain(theirs) {
            if effect.contains(&self.anything) {
                effect.extend(callers.iter().map(|caller| caller.site));
            }
        }
        self.through_anyone
            .extend(callers.iter().map(|caller| caller.func));
        for info in &mut self.infos {
            for caller in &mut info.callers {
                if caller.func == self.anyone {
                    caller.in_loop = true;
                    caller.direct = false;
                }
            }
            info.callers.sort_unstable();
            info.callers.dedup();
        }
    }

    /// Whether a required module `f` (under `name`) can execute more than once: either it is also invoked directly
    /// (e.g. `dofile`/`loadfile`/host), or `package.loaded[name]` can become falsy (`nil`/`false`) via writes, weak
    /// mode, returning `false`, or an error caught by `pcall`/`xpcall`/coroutine.
    fn module_may_repeat(&self, name: &Name, f: FuncId) -> bool {
        let loaded = lib::LOADED.at();
        if self.infos[f].repeats
            || self.is_hosted()
            || self.is_weak(loaded)
            || self.is_strange(loaded)
        {
            return true;
        }
        let cleared = self
            .find_field(loaded, name)
            .is_some_and(|loc| self.locs[loc].ty.has(NIL | ty::FALSE))
            || self.locs[self.classes[loaded].named]
                .ty
                .has(NIL | ty::FALSE);
        cleared || self.may_catch_error(f)
    }

    /// Whether any call path reaching `f` passes through a non-direct (error-catching) call.
    fn may_catch_error(&self, f: FuncId) -> bool {
        let mut seen = vec![false; self.infos.len()];
        let mut stack = vec![f];
        seen[f] = true;
        while let Some(cur) = stack.pop() {
            for caller in &self.infos[cur].callers {
                if !caller.direct {
                    return true;
                }
                if !std::mem::replace(&mut seen[caller.func], true) {
                    stack.push(caller.func);
                }
            }
        }
        false
    }

    /// A function with one call, in code that runs once and outside its loops, runs once itself, unless strangers can get
    /// at it: they may call it any number of times. A required module whose `package.loaded` entry cannot become falsy
    /// also runs at most once.
    fn find_once(&mut self) {
        for f in 0..self.infos.len() {
            self.infos[f].once = f == self.main;
        }
        let mut module_once: HashMap<FuncId, bool> = HashMap::default();
        for (name, &f) in &self.modules {
            let ok = !self.module_may_repeat(name, f);
            module_once
                .entry(f)
                .and_modify(|entry| *entry &= ok)
                .or_insert(ok);
        }
        for (f, ok) in module_once {
            if ok {
                self.infos[f].once = true;
            }
        }
        let mut changed = true;
        while changed {
            changed = false;
            for f in 0..self.infos.len() {
                let info = &self.infos[f];
                if let ([caller], false, false, false) =
                    (&info.callers[..], info.once, info.escapes, info.repeats)
                    && !caller.in_loop
                    && self.infos[caller.func].once
                    && !self.is_function_known(f)
                {
                    self.infos[f].once = true;
                    changed = true;
                }
            }
        }
    }

    fn drain(&mut self) {
        loop {
            self.reclaim();
            while let Some(f) = self.queue.pop() {
                self.queued[f] = false;
                self.walk(f);
                self.reclaim();
                assert!(
                    self.walks < WALKS * (WALKS + self.infos.len()),
                    "types settle"
                );
            }
            let crowded = std::mem::take(&mut self.crowded);
            if crowded.is_empty() {
                break;
            }
            crowded.into_iter().for_each(|(_, loc)| self.thin(loc));
            self.rename_all();
        }
    }

    /// Has every place name the classes that are left.
    fn rename_all(&mut self) {
        for loc in 0..self.locs.len() {
            let ty = &self.locs[loc].ty;
            // Neither do places that are free hold any.
            if ty.classes().len() > 0 {
                self.locs[loc].ty = self.current(&ty.clone());
            }
        }
    }

    /// Recomputes every place from the types found so far.
    fn descend(&mut self) {
        self.find_changed();
        self.old = self.locs.iter().map(|loc| loc.ty.clone()).collect();
        self.descending = true;
        for loc in &mut self.locs {
            (loc.ty, loc.writes) = (Ty::BOTTOM, 0);
        }
        // What was done to a class may have come from types wider than they are now. The host does anything to its own.
        let hosts = self.outside.as_ref().map(|outside| {
            (
                outside.class,
                outside.string_class,
                outside.string_meta_class,
            )
        });
        for (_, class) in self
            .classes
            .iter_mut()
            .enumerate()
            .filter(|(c, _)| hosts.is_none_or(|(a, b, m)| *c != a && *c != b && *c != m))
        {
            class.was_bare = std::mem::take(&mut class.bare);
            class.needs_meta = false;
            (class.listed, class.measured) = (false, false);
            (class.dynamic, class.computed) = (false, false);
        }
        self.join(self.thrown, &Ty::STR);
        self.seed_library();
        self.seed_strangers();
        self.pass_extra(self.main, &Many::any(Ty::STR));
        self.failures.clear();
        self.seen.fill(Ty::BOTTOM);
        self.calls.clear();
        self.host_calls.clear();
        for info in &mut self.infos {
            info.old_callers = std::mem::take(&mut info.callers);
            info.escapes = false;
        }
        let mut walked = vec![false; self.hir.funcs.len()];
        while let Some(first) = (0..walked.len()).find(|f| self.infos[*f].reached && !walked[*f]) {
            for f in first..walked.len() {
                if self.infos[f].reached && !std::mem::replace(&mut walked[f], true) {
                    let env = self.old[self.infos[f].env].clone();
                    self.join(self.infos[f].env, &env);
                    self.walk_or_repeat(f);
                }
            }
        }
        self.keep_records(&walked);
        self.widen_again();
        self.descending = false;
        self.find_reached();
    }

    /// Leaves out the functions that nobody calls after all.
    fn find_reached(&mut self) {
        let mut callees: Vec<Vec<FuncId>> = vec![Vec::new(); self.infos.len()];
        for (f, info) in self.infos.iter().enumerate() {
            info.callers
                .iter()
                .for_each(|caller| callees[caller.func].push(f));
        }
        let mut reached = vec![false; self.infos.len()];
        let mut next = vec![self.main];
        while let Some(f) = next.pop() {
            if !std::mem::replace(&mut reached[f], true) {
                next.append(&mut callees[f]);
            }
        }
        for (info, reached) in self.infos.iter_mut().zip(reached) {
            info.reached &= reached;
        }
        self.failures
            .retain(|failure| self.infos[failure.f].reached);
    }

    /// Gives the program's new functions, variables and expressions their places.
    fn adopt(&mut self) {
        for _ in self.vars.len()..self.hir.vars.len() {
            let loc = self.new_loc();
            self.vars.push(loc);
            self.seen.push(Ty::BOTTOM);
        }
        for _ in self.infos.len()..self.hir.funcs.len() {
            let results = (0..RESULTS).map(|_| self.new_loc()).collect();
            let (rest, extra, env) = (self.new_loc(), self.new_loc(), self.new_loc());
            self.infos.push(Info {
                results,
                rest,
                extra,
                env,
                min: usize::MAX,
                extra_min: usize::MAX,
                ..Info::default()
            });
            self.queued.push(false);
        }
        self.types.resize(self.hir.exprs, Ty::BOTTOM);
    }

    // --- places ---------------------------------------------------------------------------------------------

    fn new_loc(&mut self) -> LocId {
        self.turn();
        let age = self.spare.made;
        self.spare.made = age.checked_add(1).expect("places can be numbered");
        if let Some(loc) = self.spare.free.pop() {
            let place = &mut self.locs[loc];
            debug_assert!(place.is_blank());
            (place.age, place.is_free) = (age, false);
            return loc;
        }
        self.locs.push(Loc {
            age,
            ..Loc::default()
        });
        if self.descending {
            self.old.push(Ty::BOTTOM);
        }
        self.locs.len() - 1
    }

    /// Frees the places that classes left behind when they were united. Only between walks: a walk may unite the very
    /// classes whose places it is about to write to.
    fn reclaim(&mut self) {
        // A record names places by number: there must be none when a number is given to another place.
        debug_assert!(self.replay.has_no_records());
        #[cfg(test)]
        if self.spare.hoards {
            return;
        }
        for loc in std::mem::take(&mut self.spare.retired) {
            assert!(!self.locs[loc].is_free, "a place is freed once");
            let varies =
                |s: &strangers::Strangers| s.varying.contains_key(&(self.locs[loc].age, loc));
            // What was still written there, or may be, is kept as if the class were there: passes go by it.
            if !self.locs[loc].ty.is_bottom() || self.strangers.as_ref().is_some_and(varies) {
                continue;
            }
            self.crowded.remove(&(self.locs[loc].age, loc));
            if let Some(strangers) = &mut self.strangers {
                strangers.forget_place(loc);
            }
            self.locs[loc] = Loc {
                is_free: true,
                ..Loc::default()
            };
            self.spare.free.push(loc);
        }
    }

    fn enqueue(&mut self, f: FuncId) {
        if !self.descending && !std::mem::replace(&mut self.queued[f], true) {
            self.queue.push(f);
        }
    }

    /// A place's type, for the function being walked: it is walked again when the type grows.
    pub fn read(&mut self, loc: LocId) -> Ty {
        if self.descending {
            self.note_read(loc);
            return self.old[loc].clone();
        }
        let cur = self.cur;
        let place = &mut self.locs[loc];
        if place.read_in != self.walks {
            place.read_in = self.walks;
            if let Err(at) = place.readers.binary_search(&cur) {
                place.readers.insert(at, cur);
            }
        }
        place.ty.clone()
    }

    fn join(&mut self, loc: LocId, ty: &Ty) {
        if !self.descending && !self.is_wide(loc) && self.locs[loc].ty.covers(ty) {
            return;
        }
        // Where strangers can get at a place, even nothing has it take the type its values have in common by now.
        if !ty.is_bottom() || self.widened(loc, ty).is_some() {
            self.record(|types| Deed::Join(short(loc), types.share(ty)));
            self.store(loc, ty);
        }
    }

    fn store(&mut self, loc: LocId, ty: &Ty) {
        let mut ty = self.current(ty);
        if let Some(wide) = self.widened(loc, &ty) {
            ty = wide;
        }
        let ty = &ty;
        let place = &mut self.locs[loc];
        let old = place.ty.num;
        let (had, was_empty) = (place.ty.has(NUM), place.ty.is_bottom());
        if !place.ty.join(ty) {
            return;
        }
        self.grown += 1;
        if had && place.ty.num != old && !self.descending {
            place.growths += 1;
            if place.growths > GROWTHS {
                place.ty.widen(old);
            }
        }
        let count = place.ty.classes().len();
        if count > CLASSES && !self.descending {
            self.crowded.insert((place.age, loc));
            if count > CROWD {
                self.thin(loc);
            }
        }
        if was_empty {
            self.note_filling(loc);
        }
        if !self.descending {
            for &reader in &self.locs[loc].readers {
                if !std::mem::replace(&mut self.queued[reader], true) {
                    self.queue.push(reader);
                }
            }
        }
    }

    /// Stores into a place from the expression numbered `site`.
    fn write(&mut self, loc: LocId, ty: &Ty, site: usize) {
        if ty.is_bottom() {
            return;
        }
        let place = &self.locs[loc];
        if !self.descending
            && (place.writes == 2 || place.writes == 1 && place.write == site)
            && !self.is_wide(loc)
            && place.ty.covers(ty)
        {
            self.locs[loc].write = site;
            return;
        }
        self.record(|types| Deed::Write(short(loc), short(site), types.share(ty)));
        self.store_at(loc, ty, site);
    }

    fn store_at(&mut self, loc: LocId, ty: &Ty, site: usize) {
        let place = &mut self.locs[loc];
        if place.writes == 0 || place.write != site {
            place.writes = (place.writes + 1).min(2);
            place.write = site;
        }
        self.store(loc, ty);
    }

    fn see(&mut self, var: VarId, ty: &Ty) {
        self.record(|types| Deed::See(short(var), types.share(ty)));
        self.seen[var].join(ty);
    }

    /// Has a place count as one that is written more than once.
    fn rewrite(&mut self, loc: LocId, which: Rewrite) {
        self.record(|_| Deed::Rewrite(short(loc), which));
        self.count_rewrite(loc, which);
    }

    fn count_rewrite(&mut self, loc: LocId, which: Rewrite) {
        let place = &mut self.locs[loc];
        let counts = match which {
            Rewrite::Any => true,
            Rewrite::Written => place.writes == 1,
            Rewrite::WrittenAt(site) => place.writes == 1 && short(place.write) == site,
        };
        if counts {
            place.writes = 2;
        }
    }

    /// A variable's type where `site` reads it: with the nil it starts from, unless its one write came first.
    fn read_variable(&mut self, var: VarId, site: usize) -> Ty {
        let loc = self.vars[var];
        let ty = self.read(loc);
        let unset =
            self.hir.vars[var].starts_nil && !self.ask(Question::Set(short(site), short(loc)));
        if unset { ty.or(&Ty::NIL) } else { ty }
    }

    // --- classes --------------------------------------------------------------------------------------------

    pub fn class(&self, mut c: ClassId) -> ClassId {
        while let Some(into) = self.classes[c].merged {
            c = into;
        }
        c
    }

    /// The classes a value can be of.
    pub fn classes_of(&self, ty: &Ty) -> Vec<ClassId> {
        let mut classes: Vec<ClassId> = ty.classes().map(|c| self.class(c)).collect();
        if self.united {
            classes.sort_unstable();
            classes.dedup();
        }
        classes
    }

    fn new_class(&mut self, ctor: Option<usize>) -> ClassId {
        let [elem, named, other, all, keys, meta] = [(); 6].map(|()| self.new_loc());
        self.classes.push(Class {
            elem,
            named,
            other,
            all,
            keys,
            meta,
            ctor,
            foreign: ctor.is_none(),
            ..Class::default()
        });
        self.classes.len() - 1
    }

    /// The class of the tables made at an expression.
    fn class_at(&mut self, site: usize) -> ClassId {
        let once = self.infos[self.cur].once && self.loops == 0;
        let c = match self.class_of.get(&site) {
            Some(&c) => c,
            None => {
                let c = self.new_class(Some(site));
                self.class_of.insert(site, c);
                c
            }
        };
        let class = &self.classes[c];
        self.set_once(c, once && class.merged.is_none() && !class.shared);
        c
    }

    fn set_once(&mut self, c: ClassId, once: bool) {
        self.record(|_| Deed::SetOnce(short(c), once));
        self.classes[c].once = once;
    }

    fn bear(&mut self, c: ClassId, born: HashSet<Name>) {
        let born = Rc::new(born);
        self.record(|_| Deed::Bear(short(c), born.clone()));
        self.classes[c].bear(&born);
    }

    fn mark(&mut self, c: ClassId, mark: Mark) {
        self.record(|_| Deed::Mark(short(c), mark));
        *self.classes[c].marked(mark) = true;
    }

    /// A type with the classes that are left.
    fn current(&mut self, ty: &Ty) -> Ty {
        let mut ty = ty.clone();
        if let (Some(set), true) = (&ty.objs, self.united) {
            ty.objs = Some(match self.renamed.get(&set.id()) {
                Some(known) => known.clone(),
                None => {
                    let renamed = set.with_tables(|c| self.class(c as ClassId) as Obj);
                    self.renamed.insert(set.id(), renamed.clone());
                    renamed
                }
            });
        }
        ty
    }

    /// Unites classes of a place that has too many: tables of plain data by the names of their fields, those with the
    /// same metatable, and only then those that hold functions.
    fn thin(&mut self, loc: LocId) {
        let ty = self.current(&self.locs[loc].ty.clone());
        let classes: Vec<ClassId> = self
            .classes_of(&ty)
            .into_iter()
            .filter(|c| !self.classes[*c].fixed && !self.is_outside(*c))
            .collect();
        self.locs[loc].ty = ty;
        if classes.len() <= CLASSES {
            return;
        }
        let (plain, objects): (Vec<_>, Vec<_>) =
            classes.into_iter().partition(|c| self.is_plain(*c));
        let (instances, data): (Vec<_>, Vec<_>) = plain
            .into_iter()
            .partition(|c| self.locs[self.classes[*c].meta].ty.has(TABLE));
        let mut shapes: BTreeMap<Vec<&Name>, Vec<ClassId>> = BTreeMap::new();
        for &c in &data {
            let fields = self.classes[c]
                .fields
                .iter()
                .filter(|(_, loc)| !self.locs[*loc].ty.is_bottom());
            let mut names: Vec<&Name> = fields.map(|(name, _)| name).collect();
            names.sort_unstable();
            shapes.entry(names).or_default().push(c);
        }
        let mut groups: Vec<Vec<ClassId>> = if shapes.len() <= SHAPES {
            shapes.into_values().collect()
        } else {
            vec![data]
        };
        let mut kinds: BTreeMap<Vec<ClassId>, Vec<ClassId>> = BTreeMap::new();
        for &c in &instances {
            kinds
                .entry(self.classes_of(&self.locs[self.classes[c].meta].ty))
                .or_default()
                .push(c);
        }
        groups.extend(if kinds.len() <= SHAPES {
            kinds.into_values().collect()
        } else {
            vec![instances]
        });
        groups.extend((objects.len() > OBJECTS).then_some(objects));
        groups.iter().for_each(|group| self.unite(group));
        self.locs[loc].ty = self.current(&self.locs[loc].ty.clone());
    }

    /// Whether tables of a class hold no functions and are no metatables.
    fn is_plain(&self, c: ClassId) -> bool {
        let class = &self.classes[c];
        let event = |(name, loc): &(Name, LocId)| {
            name.starts_with(b"__") && !self.locs[*loc].ty.is_bottom()
        };
        ![class.elem, class.all]
            .iter()
            .any(|loc| self.locs[*loc].ty.has(FUNC))
            && !class.fields.iter().any(event)
    }

    fn unite(&mut self, classes: &[ClassId]) {
        let Some((&into, others)) = classes.split_first() else {
            return;
        };
        self.united |= !others.is_empty();
        // All are one before any place is moved: what a set of classes becomes is remembered.
        let mut united = Vec::new();
        for &c in others {
            united.push(std::mem::take(&mut self.classes[c]));
            self.classes[c].merged = Some(into);
        }
        self.renamed.clear();
        for class in united {
            let kept = &self.classes[into];
            let pairs = [
                (class.elem, kept.elem),
                (class.named, kept.named),
                (class.other, kept.other),
                (class.all, kept.all),
                (class.keys, kept.keys),
                (class.meta, kept.meta),
            ];
            let mut born = std::mem::take(&mut self.classes[into].born);
            Rc::make_mut(&mut born).retain(|name| class.born.contains(name));
            let kept = &mut self.classes[into];
            kept.born = born;
            if kept.init_cap != class.init_cap {
                kept.init_cap = 0;
            }
            (kept.once, kept.shared) = (false, true);
            kept.listed |= class.listed;
            kept.measured |= class.measured;
            kept.dynamic |= class.dynamic;
            kept.computed |= class.computed;
            kept.bare |= class.bare;
            kept.was_bare |= class.was_bare;
            kept.needs_meta |= class.needs_meta;
            kept.foreign |= class.foreign;
            for name in class.write_order {
                let to = self.field(into, &name);
                if !self.locs[to].in_write_order {
                    self.locs[to].in_write_order = true;
                    self.classes[into].write_order.push(name);
                }
            }
            for (from, to) in pairs {
                self.move_loc(from, to);
            }
            for (name, from) in class.fields {
                let to = self.field(into, &name);
                self.move_loc(from, to);
            }
        }
    }

    /// Whether `f` is among the reached readers of `place`.
    pub fn is_read_by(&self, place: &Loc, f: FuncId) -> bool {
        self.infos[f].reached
            && (place.readers.binary_search(&f).is_ok()
                || (place.readers.binary_search(&self.anyone).is_ok()
                    && self.through_anyone.contains(&f)))
    }

    /// The reached functions whose walks have read `place` (plus any in `extra`), sorted and deduplicated. Those that
    /// did by calling what may be any function are `through_anyone`, one number for them all when non-empty.
    pub fn readers_into(
        &self,
        place: &Loc,
        through_anyone: Option<usize>,
        extra: Option<&[FuncId]>,
        out: &mut Vec<FuncId>,
    ) {
        out.clear();
        let mut saw_anyone = false;
        for &f in &place.readers {
            if f == self.anyone {
                saw_anyone = true;
            } else if self.infos[f].reached {
                out.push(f);
            }
        }
        if saw_anyone && let Some(through) = through_anyone {
            out.push(through);
        }
        if let Some(extra) = extra {
            out.extend_from_slice(extra);
        }
        if saw_anyone || extra.is_some() {
            out.sort_unstable();
            out.dedup();
        }
    }

    fn move_loc(&mut self, from: LocId, to: LocId) {
        let age = self.locs[from].age;
        let old = std::mem::replace(
            &mut self.locs[from],
            Loc {
                age,
                ..Loc::default()
            },
        );
        // A class that was united before has no places of its own, and names the first of all.
        if !LASTING.contains(&from) {
            self.spare.retired.push(from);
        }
        self.locs[to].writes = 2;
        self.join(to, &old.ty);
        self.vary_like((age, from), to);
        if !old.readers.is_empty() {
            if !self.descending {
                for &reader in &old.readers {
                    if !std::mem::replace(&mut self.queued[reader], true) {
                        self.queue.push(reader);
                    }
                }
            }
            let dst = &mut self.locs[to].readers;
            if dst.is_empty() {
                *dst = old.readers;
            } else {
                let mut merged = Vec::with_capacity(dst.len() + old.readers.len());
                let (a, b) = (&dst[..], &old.readers[..]);
                let (mut i, mut j) = (0, 0);
                while i < a.len() && j < b.len() {
                    match a[i].cmp(&b[j]) {
                        std::cmp::Ordering::Less => {
                            merged.push(a[i]);
                            i += 1;
                        }
                        std::cmp::Ordering::Greater => {
                            merged.push(b[j]);
                            j += 1;
                        }
                        std::cmp::Ordering::Equal => {
                            merged.push(a[i]);
                            i += 1;
                            j += 1;
                        }
                    }
                }
                merged.extend_from_slice(&a[i..]);
                merged.extend_from_slice(&b[j..]);
                *dst = merged;
            }
        }
    }

    /// The place of a constant field of a class; asking for one makes it.
    pub fn field(&mut self, c: ClassId, name: &Name) -> LocId {
        if let Some(loc) = self.classes[c].index.get(name) {
            return *loc;
        }
        if self.is_strange(c) {
            return self.classes[c].all;
        }
        let loc = self.new_loc();
        self.classes[c].fields.push((name.clone(), loc));
        self.classes[c].index.insert(name.clone(), loc);
        loc
    }

    pub fn find_field(&self, c: ClassId, name: &[u8]) -> Option<LocId> {
        self.classes[c].index.get(name).copied()
    }

    /// What a class's own field can hold at `site`; nil stands for its absence.
    fn own_field(&mut self, c: ClassId, name: &Name, site: usize) -> Ty {
        let loc = self.field(c, name);
        self.note_class(c);
        let (at, place) = (short(site), short(loc));
        let set = self.classes[c].once && self.ask(Question::Set(at, place));
        let given = self.classes[c].given.get(name);
        let given = given.map(|given| (given.stored, given.first.clone()));
        let mut ty = match given {
            // Strangers may put back what was there first, or store early what comes later.
            _ if self.strangers.is_some() => self.read(loc),
            Some((stored, _)) if set => self.read(stored),
            Some((_, first)) if self.ask(Question::Untouched(at, place)) => first,
            _ => self.read(loc),
        };
        ty.join(&self.read(self.classes[c].named));
        let there = set || self.classes[c].born.contains(name);
        if there && !self.may_forget(c) {
            return ty;
        }
        ty.or(&Ty::NIL)
    }

    /// Notes that the length of some tables shows.
    fn measure(&mut self, tables: &Ty) {
        for c in self.classes_of(tables) {
            self.mark(c, Mark::Measured);
        }
    }

    /// Whether neither the length of a class's tables shows nor the order of their keys. Strangers can ask for both.
    pub fn is_loose(&self, c: ClassId) -> bool {
        let class = &self.classes[c];
        !class.listed && !class.measured && !class.foreign && self.strangers.is_none()
    }

    /// Whether the collector may take values out of a class's tables, as far as is known now.
    fn may_forget(&mut self, c: ClassId) -> bool {
        let metas = self.read(self.classes[c].meta);
        self.classes_of(&metas).into_iter().any(|m| {
            let mode = self.find_field(m, b"__mode");
            let mode = mode.unwrap_or_else(|| self.field(m, &b"__mode"[..].into()));
            takes(&self.read(mode).or(&self.read(self.classes[m].named)), b"v")
        })
    }

    /// The same, once all is known.
    pub fn forgets(&self, c: ClassId) -> bool {
        self.lets_go(c, b"v")
    }

    /// Whether such a table may let go of its keys or values.
    pub fn is_weak(&self, c: ClassId) -> bool {
        self.lets_go(c, b"kv")
    }

    /// Whether the program may give such a table a mode under a name that it computes.
    pub fn may_be_moded(&self, c: ClassId) -> bool {
        takes(&self.locs[self.classes[c].named].ty, b"kv")
    }

    fn lets_go(&self, c: ClassId, of: &[u8]) -> bool {
        if self.is_strange(c) {
            // What they hold is theirs to lose.
            return false;
        }
        let metas = self.classes_of(&self.locs[self.classes[c].meta].ty);
        metas.into_iter().any(|m| {
            let mode = self.find_field(m, b"__mode");
            let modes = [mode, Some(self.classes[m].named)];
            let mut modes = modes.into_iter().flatten();
            modes.any(|mode| takes(&self.locs[mode].ty, of))
        })
    }

    /// The program's functions that the collector may call.
    pub fn finalizers(&self) -> Vec<FuncId> {
        let mut found = Vec::new();
        for m in self.classes_of(&self.locs[self.classes[0].meta].ty) {
            if self.is_strange(m) {
                continue;
            }
            let own = self.find_field(m, b"__gc").into_iter();
            for loc in own.chain([self.classes[m].named]) {
                let functions = self.locs[loc].ty.each_function();
                found.extend(
                    functions
                        .take_while(|f| *f < BUILTIN)
                        .map(|f| (f - FUNCTION) as FuncId),
                );
            }
        }
        found
    }

    /// What has a metatable among some values: each class of tables, strings, userdata.
    fn owners(&self, ty: &Ty) -> Vec<Owner> {
        let mut owners: Vec<Owner> = self.classes_of(ty).into_iter().map(Owner::Class).collect();
        owners.extend(ty.has(STR).then_some(Owner::String));
        owners.extend(ty.has(ty::USER).then_some(Owner::User));
        owners
    }

    /// The metatables of an owner. A userdata's are the string buffers' and those of proxies.
    fn metas_of(&mut self, owner: Owner) -> Ty {
        match owner {
            Owner::Class(c) => self.read(self.classes[c].meta),
            Owner::String => Ty::obj(lib::STRING_META.at() as Obj),
            Owner::User => {
                Ty::obj(lib::BUFFER_META.at() as Obj).or(&self.read(self.classes[0].meta))
            }
        }
    }

    /// `o.name`.
    pub fn get_field(&mut self, o: &Ty, name: &Name, site: usize) -> Ty {
        self.get_key(o, &Ty::string(name), site)
    }

    /// `o[key]`, through `__index`: each owner that leads to is met once.
    pub fn get_key(&mut self, o: &Ty, key: &Ty, site: usize) -> Ty {
        let (mut result, mut owners, mut at) = (Ty::BOTTOM, self.owners(o), 0);
        let mut checked_meta: Vec<ClassId> = Vec::new();
        while at < owners.len() {
            // Those that lack the key, by their metatables: many owners have the same.
            let mut lacking: Vec<(Ty, Vec<Owner>)> = Vec::new();
            for owner in owners[at..].iter().copied() {
                at += 1;
                if let Some(metas) = self.look_in(owner, key, site, &mut result) {
                    if let Owner::Class(c) = owner
                        && !metas.is_bottom()
                        && !metas.has(NIL)
                    {
                        checked_meta.push(c);
                    }
                    match lacking.iter_mut().find(|(known, _)| *known == metas) {
                        Some((_, these)) => these.push(owner),
                        None => lacking.push((metas, vec![owner])),
                    }
                }
            }
            for (metas, these) in lacking {
                let handler = self.handlers(&metas, "__index", site);
                if handler.has(NIL) {
                    result.join(&Ty::NIL);
                }
                if handler.has(FUNC) {
                    let given = self.call_handler(
                        &handler.keep(FUNC),
                        &Many::list(vec![Owner::all(&these), key.clone()]),
                        site,
                    );
                    result.join(&given.get(0));
                }
                self.lead_to(&handler, &mut owners);
            }
        }
        if !result.is_bottom() && !result.has(NIL) {
            for c in checked_meta {
                self.mark(c, Mark::NeedsMeta);
            }
        }
        result
    }

    /// What a owner itself has under a key; its metatables, when it may lack it.
    fn look_in(&mut self, owner: Owner, key: &Ty, site: usize, result: &mut Ty) -> Option<Ty> {
        let Owner::Class(c) = owner else {
            return Some(self.metas_of(owner));
        };
        if self.is_strange(c) {
            // Whatever it is, and whatever its metamethods do.
            self.hand_over(key);
            self.touch(site);
            self.raise();
            result.join(&self.anything().unwrap_or_default());
            return None;
        }
        let own = match key.one_string() {
            Some(name) => self.own_field(c, &name.clone(), site),
            None => self.own_key(c, key),
        };
        result.join(&own.without(NIL));
        if !own.has(NIL) {
            return None;
        }
        let metas = self.metas_of(owner);
        self.note_class(c);
        let class = &self.classes[c];
        let (once, meta) = (class.once, class.meta);
        let bare = match self.descending {
            true => class.was_bare,
            false => class.bare,
        } && !(once && self.ask(Question::Set(short(site), short(meta))));
        if metas.has(NIL) || metas.is_bottom() || bare {
            result.join(&Ty::NIL);
        }
        Some(metas)
    }

    /// The owners a metamethod that is no function leads to.
    fn lead_to(&self, handler: &Ty, owners: &mut Vec<Owner>) {
        for next in self.owners(handler) {
            if !owners.contains(&next) {
                owners.push(next);
            }
        }
    }

    /// What a class's own computed key can hold.
    fn own_key(&mut self, c: ClassId, key: &Ty) -> Ty {
        let mut ty = Ty::NIL;
        if key.has(NUM) {
            ty.join(&self.read(self.classes[c].elem));
        }
        if key.has(STR) {
            self.mark(c, Mark::Computed);
            match key.strings().map(<[Name]>::to_vec) {
                Some(names) if names.len() <= 8 => {
                    for name in names {
                        let loc = self.field(c, &name);
                        ty.join(&self.read(loc));
                    }
                    ty.join(&self.read(self.classes[c].named));
                }
                _ => _ = ty.join(&self.read(self.classes[c].all)),
            }
        }
        if key.has(!(NUM | STR | NIL)) {
            ty.join(&self.read(self.classes[c].other));
        }
        ty
    }

    /// Stores into a class without metamethods.
    pub fn set_own(&mut self, c: ClassId, key: &Ty, value: &Ty, site: usize) {
        if self.is_strange(c) {
            // It may be one of the program's own, where the value may not belong.
            self.hand_over(key);
            self.hand_over(value);
            self.touch(site);
            self.raise();
            return;
        }
        if self.strangers.is_some() {
            // A `require` asks what became of the searchers.
        } else if c == self.class(lib::LOADERS.at()) {
            // Nobody would ask it.
            self.doubt(site, "a searcher added to package.loaders, though modules are found when the program is compiled");
        }
        let may_be_loaders = |names: &[Name]| names.iter().any(|name| **name == *b"loaders");
        if lib::library("package").is_some_and(|package| c == self.class(package.at()))
            && key.has(STR)
            && key.strings().is_none_or(may_be_loaders)
            && self.strangers.is_none()
        {
            self.doubt(
                site,
                "package.loaders replaced, though modules are found when the program is compiled",
            );
        }
        if key.has(NUM) {
            self.write(self.classes[c].elem, value, site);
            if !key.num.is_exact() {
                self.join(self.classes[c].keys, &Ty::num(key.num));
            }
        }
        if key.has(STR) {
            match key.strings().map(<[Name]>::to_vec) {
                Some(names) if names.len() <= 8 => self.set_named(c, &names, value, site),
                _ => {
                    self.mark(c, Mark::Dynamic);
                    self.mark(c, Mark::Computed);
                    self.write(self.classes[c].named, value, site);
                    self.write(self.classes[c].keys, &key.keep(STR), site);
                }
            }
            self.join(self.classes[c].all, value);
        }
        let objects = key.without(NUM | STR | NIL);
        if !objects.is_bottom() {
            self.write(self.classes[c].other, value, site);
            self.write(self.classes[c].keys, &objects, site);
            self.join(self.classes[c].all, value);
        }
    }

    /// The same under one of some names.
    fn set_named(&mut self, c: ClassId, names: &[Name], value: &Ty, site: usize) {
        let sure = names.len() == 1;
        if !sure {
            self.mark(c, Mark::Computed);
        }
        for name in names {
            let loc = self.field(c, name);
            if !value.only(NIL) && !self.locs[loc].in_write_order {
                self.locs[loc].in_write_order = true;
                self.classes[c].write_order.push(name.clone());
            }
            self.write(loc, value, site);
            if !sure {
                self.rewrite(loc, Rewrite::Any);
            }
            if let Some(stored) = self.classes[c].given.get(name).map(|given| given.stored) {
                self.join(stored, value);
            }
        }
    }

    /// `o[key] = value`, through `__newindex`.
    fn set_key(&mut self, o: &Ty, key: &Ty, value: &Ty, site: usize) {
        let mut owners = self.owners(o);
        // One of several tables, or nothing at all when a metamethod takes the value: no field is sure to be set.
        let sure = match owners[..] {
            [owner] => {
                let metas = self.metas_of(owner);
                self.handlers(&metas, "__newindex", site)
                    .without(NIL)
                    .is_bottom()
            }
            _ => false,
        };
        let mut at = 0;
        while at < owners.len() {
            let mut handled: Vec<(Ty, Vec<Owner>)> = Vec::new();
            for owner in owners[at..].iter().copied() {
                at += 1;
                if let Owner::Class(c) = owner
                    && self.is_strange(c)
                {
                    self.set_own(c, key, value, site);
                    continue;
                }
                let metas = self.metas_of(owner);
                if let Owner::Class(c) = owner {
                    self.set_own(c, key, value, site);
                    if let (Some(name), false) = (key.one_string(), sure) {
                        let loc = self.field(c, &name.clone());
                        self.rewrite(loc, Rewrite::Any);
                    }
                }
                match handled.iter_mut().find(|(known, _)| *known == metas) {
                    Some((_, these)) => these.push(owner),
                    None => handled.push((metas, vec![owner])),
                }
            }
            for (metas, these) in handled {
                let handler = self.handlers(&metas, "__newindex", site);
                if handler.has(FUNC) {
                    let args = vec![Owner::all(&these), key.clone(), value.clone()];
                    self.call_handler(&handler.keep(FUNC), &Many::list(args), site);
                }
                self.lead_to(&handler, &mut owners);
            }
        }
    }

    /// The keys and values `pairs` shows.
    pub fn list(&mut self, t: &Ty) -> (Ty, Ty) {
        let (mut keys, mut values) = (Ty::BOTTOM, Ty::BOTTOM);
        for c in self.classes_of(t) {
            self.mark(c, Mark::Listed);
            let elem = self.read(self.classes[c].elem);
            if !elem.without(NIL).is_bottom() {
                keys.join(&Ty::within(ty::EXACT));
            }
            values.join(&elem);
            values.join(&self.read(self.classes[c].all));
            keys.join(&self.read(self.classes[c].keys));
            // A field made later must bring this function back: reading `all` does.
            if !(keys.has(STR) && keys.stems().is_none()) {
                for at in 0..self.classes[c].fields.len() {
                    if self.is_ever_filled(self.classes[c].fields[at].1) {
                        keys.join(&Ty::string(&self.classes[c].fields[at].0));
                        if keys.stems().is_none() {
                            break;
                        }
                    }
                }
            }
        }
        (keys.without(NIL), values.without(NIL))
    }

    // --- metamethods ----------------------------------------------------------------------------------------

    /// What some metatables hold for an event.
    fn handlers(&mut self, metas: &Ty, event: &str, site: usize) -> Ty {
        let (event, mut all) = (Name::from(event.as_bytes()), Ty::BOTTOM);
        for m in self.classes_of(metas) {
            all.join(&self.own_field(m, &event, site));
        }
        all
    }

    fn call_handler(&mut self, handler: &Ty, args: &Many, site: usize) -> Many {
        self.within += 1;
        let given = self.call(handler, args, site, true);
        self.within -= 1;
        given
    }

    /// What a metamethod gives when some operand has it.
    fn meta_call(&mut self, on: &[&Ty], event: &str, args: &[&Ty], site: usize) -> Ty {
        self.meta_calls(on, event, args, site)
            .map_or(Ty::BOTTOM, |given| given.get(0))
    }

    /// Calls the metamethods the operands may have.
    fn meta_calls(&mut self, on: &[&Ty], event: &str, args: &[&Ty], site: usize) -> Option<Many> {
        let mut metas = Ty::BOTTOM;
        for kind in on.iter().flat_map(|ty| self.owners(ty)).collect::<Vec<_>>() {
            metas.join(&self.metas_of(kind));
        }
        let handler = self.handlers(&metas, event, site).without(NIL);
        let args = || Many::list(args.iter().map(|ty| (*ty).clone()).collect());
        (!handler.is_bottom()).then(|| self.call_handler(&handler, &args(), site))
    }

    /// Compares two values: a metamethod is called only when both, of one kind, have it.
    pub(super) fn compared(&mut self, x: &Ty, y: &Ty, event: &str, site: usize) {
        let (x, y) = (self.having(x, event, site), self.having(y, event, site));
        for kind in [TABLE, ty::USER] {
            let (x, y) = (x.keep(kind), y.keep(kind));
            if !x.is_bottom() && !y.is_bottom() {
                self.meta_call(&[&x], event, &[&x, &y], site);
            }
        }
    }

    /// Those of some values that may have a metamethod.
    fn having(&mut self, ty: &Ty, event: &str, site: usize) -> Ty {
        let (mut all, mut known): (Vec<Owner>, Vec<(Ty, bool)>) = (Vec::new(), Vec::new());
        for owner in self.owners(&ty.keep(TABLE | ty::USER)) {
            let metas = self.metas_of(owner);
            let has = known
                .iter()
                .find(|(those, _)| *those == metas)
                .map(|(_, has)| *has);
            let has = has.unwrap_or_else(|| {
                let has = !self.handlers(&metas, event, site).without(NIL).is_bottom();
                known.push((metas, has));
                has
            });
            if has {
                all.push(owner);
            }
        }
        Owner::all(&all)
    }

    // --- calls ----------------------------------------------------------------------------------------------

    pub fn reach(&mut self, f: FuncId) {
        if !self.infos[f].reached {
            self.infos[f].reached = true;
            let globals = Ty::obj(GLOBALS as Obj);
            if self.locs[self.infos[f].env].ty.is_bottom() {
                self.store(self.infos[f].env, &globals);
            }
            if !self.locs[self.running].readers.is_empty() {
                self.store(self.running, &Ty::obj(FUNCTION + f as Obj));
            }
            self.enqueue(f);
        }
    }

    /// The functions `debug.getinfo` may find running.
    pub(super) fn running(&mut self) -> Ty {
        self.go_unrecorded();
        let reached: Vec<Obj> = (0..self.infos.len())
            .filter(|&f| self.infos[f].reached)
            .map(|f| FUNCTION + f as Obj)
            .collect();
        self.join(self.running, &Ty::of_set(Set::of(reached)));
        self.read(self.running)
    }

    /// Calls every function a value can be. `escapes`: the call goes through the function's value.
    pub fn call(&mut self, callee: &Ty, args: &Many, site: usize, escapes: bool) -> Many {
        self.call_tail(callee, args, site, escapes, false)
    }

    pub(super) fn call_tail(
        &mut self,
        callee: &Ty,
        args: &Many,
        site: usize,
        escapes: bool,
        tail: bool,
    ) -> Many {
        // In tail position `error` takes its caller's place, and whom level 2 is about may be past a protected call.
        self.traced |= tail && builtins::is_error_from_afar(callee, &args.get(1));
        if let Some(given) = self.call_strange(callee, args, site, escapes) {
            return given;
        }
        if callee.each_of_host().next().is_some() {
            self.visit(Visit::HostCall, site);
        }
        // `pcall` of anything calls `pcall` of anything: such calls are all the same one, made by a function of its own.
        let library = callee.each_builtin().count();
        let own = library == 0 && !callee.has(INDEXED);
        let kinds = callee.count_objects()
            + usize::from(callee.has(STR))
            + usize::from(callee.has(ty::USER));
        let followed = match self.within {
            0 => library <= FOLLOWED || self.cur == self.anyone,
            1 | 2 => own || kinds <= FEW,
            3..NESTED => own || kinds == 1,
            _ => own,
        };
        if followed {
            return self.call_each(callee, args, site, escapes, tail);
        }
        let mut given = args.clone();
        given.vals.insert(0, callee.clone());
        given.min += 1;
        if callee.each_builtin().any(builtins::is_loader) {
            self.doubt(
                site,
                "a loader among the functions another function may call",
            );
        }
        self.call_function_tail(self.anyone, &given, site, true, tail)
            .unwrap_or_else(Many::unreached)
    }

    fn call_each(
        &mut self,
        callee: &Ty,
        args: &Many,
        site: usize,
        escapes: bool,
        tail: bool,
    ) -> Many {
        let mut results: Vec<Many> = Vec::new();
        let functions: Vec<Obj> = callee.each_function().collect();
        for &function in &functions {
            results.extend(if function >= HOST {
                Some(self.call_host(function, args, site))
            } else if function >= BUILTIN {
                self.within += 1;
                let walk = |flow: &mut Self| flow.builtin(function - BUILTIN, args, site);
                let given = self.telling(Some(function), args, site, walk);
                self.within -= 1;
                given
            } else {
                self.call_function_tail(
                    (function - FUNCTION) as FuncId,
                    args,
                    site,
                    escapes || functions.len() > 1,
                    tail,
                )
            });
        }
        let mut callable: Vec<(Ty, Vec<Owner>)> = Vec::new();
        for kind in self.owners(callee) {
            let metas = self.metas_of(kind);
            if metas.is_bottom() {
                continue;
            }
            match callable.iter_mut().find(|(known, _)| *known == metas) {
                Some((_, these)) => these.push(kind),
                None => callable.push((metas, vec![kind])),
            }
        }
        for (metas, these) in callable {
            let handler = self.handlers(&metas, "__call", site).keep(CALLED);
            if !handler.is_bottom() {
                let mut with_self = args.clone();
                with_self.vals.insert(0, Owner::all(&these));
                with_self.min += 1;
                results.push(self.call_handler(&handler, &with_self, site));
            }
        }
        // Nothing returned yet: the code after the call is not reached yet either.
        let mut results = results.into_iter();
        let first = results.next().unwrap_or_else(Many::unreached);
        results.fold(first, |mut all, given| {
            all.join(&given);
            all
        })
    }

    pub fn call_function(
        &mut self,
        f: FuncId,
        args: &Many,
        site: usize,
        escapes: bool,
    ) -> Option<Many> {
        self.call_function_tail(f, args, site, escapes, false)
    }

    fn call_function_tail(
        &mut self,
        f: FuncId,
        args: &Many,
        site: usize,
        escapes: bool,
        tail: bool,
    ) -> Option<Many> {
        let caller = Caller {
            func: self.cur,
            site,
            in_loop: self.loops > 0,
            direct: !escapes && self.within == 0 && self.tolerating == 0,
            tail: tail && self.within == 0,
            tolerant: self.tolerating > 0,
        };
        let new_call = self.add_caller(f, caller);
        if new_call {
            self.record(|_| Deed::Call(short(f), Box::new(caller)));
        }
        if escapes {
            self.record(|_| Deed::Escape(short(f)));
            self.infos[f].escapes = true;
        }
        if self.infos[f].asks_caller {
            let new_asked = !self.infos[f].asked.contains(&self.cur);
            if new_asked {
                self.infos[f].asked.push(self.cur);
                self.turn();
            }
            if new_asked || (new_call && (!caller.direct || caller.tail)) {
                self.enqueue(f);
            }
        }
        let params = self.hir.funcs[f].params.clone();
        for (i, param) in params.iter().enumerate() {
            let ty = args.get(i);
            self.write(self.vars[*param], &ty, usize::MAX);
        }
        if self.hir.funcs[f].vararg {
            self.pass_extra(f, &args.skip(params.len()));
        }
        self.raise_as(f);
        self.results(f)
    }

    /// Reaches a function by a call. True if that is new in this pass.
    fn add_caller(&mut self, f: FuncId, caller: Caller) -> bool {
        self.reach(f);
        let is_new = self.calls.insert((f, caller));
        if is_new {
            self.infos[f].callers.push(caller);
        }
        is_new
    }

    fn pass_extra(&mut self, f: FuncId, extra: &Many) {
        let loc = self.infos[f].extra;
        for ty in extra.vals.iter().chain(&extra.rest) {
            self.join(loc, ty);
        }
        let info = &mut self.infos[f];
        let before = (info.extra_min, info.extra_max);
        info.extra_min = info.extra_min.min(extra.min);
        info.extra_max = info.extra_max.max(if extra.rest.is_some() {
            usize::MAX
        } else {
            extra.vals.len()
        });
        if before != (info.extra_min, info.extra_max) {
            self.turn();
            self.enqueue(f);
        }
    }

    /// What a function gives its callers, once it returned at all.
    pub fn results(&mut self, f: FuncId) -> Option<Many> {
        let cur = self.cur;
        let info = &mut self.infos[f];
        if info.ret_read_in != self.walks {
            info.ret_read_in = self.walks;
            if !info.ret_readers.contains(&cur) {
                info.ret_readers.push(cur);
            }
        }
        if !info.returns {
            return None;
        }
        let (min, max) = (info.min, info.max);
        let rest = info.rest;
        let vals = (0..max.min(RESULTS))
            .map(|i| self.read(self.infos[f].results[i]))
            .collect();
        Some(Many {
            vals,
            min: min.min(RESULTS),
            rest: (max > RESULTS).then(|| self.read(rest)),
        })
    }

    fn returned(&mut self, values: &Many, site: usize) {
        let cur = self.cur;
        for (i, ty) in values.vals.iter().enumerate() {
            let loc = self.infos[cur]
                .results
                .get(i)
                .copied()
                .unwrap_or(self.infos[cur].rest);
            self.write(loc, ty, site);
        }
        if let Some(rest) = &values.rest {
            for i in values.vals.len()..RESULTS {
                self.write(self.infos[cur].results[i], rest, site);
            }
            self.write(self.infos[cur].rest, rest, site);
        }
        let max = if values.rest.is_some() {
            usize::MAX
        } else {
            values.vals.len()
        };
        let info = &mut self.infos[cur];
        let before = (info.min, info.max, info.returns);
        info.min = info.min.min(values.min);
        info.max = info.max.max(max);
        info.returns = true;
        if before != (info.min, info.max, true) {
            self.turn();
            for reader in self.infos[cur].ret_readers.clone() {
                self.enqueue(reader);
            }
        }
    }

    // --- statements -----------------------------------------------------------------------------------------

    fn walk(&mut self, f: FuncId) {
        self.walks += 1;
        self.cur = f;
        self.facts.clear();
        self.outcomes.clear();
        self.loops = 0;
        self.inside.clear();
        let body = self.hir.funcs[f].body.clone();
        for param in self.hir.funcs[f].params.clone() {
            let ty = self.read(self.vars[param]);
            self.learn(param, ty);
        }
        if self.block(&body) {
            self.returned(&Many::none(), usize::MAX);
        }
        if f == self.main {
            self.walk_host();
        }
    }

    /// Whether only this function's visible assignments change a variable.
    fn is_tracked(&self, var: VarId) -> bool {
        let v = &self.hir.vars[var];
        v.func == self.cur && !(v.captured && v.writes > 0)
    }

    fn learn(&mut self, var: VarId, ty: Ty) {
        if !self.is_tracked(var) {
            return;
        }
        match self.facts.iter_mut().find(|(v, _)| *v == var) {
            Some((_, known)) => *known = ty,
            None => self.facts.push((var, ty)),
        }
    }

    /// Notes what an operation that did not fail says of a variable: it was of one of these kinds.
    fn prove(&mut self, e: &Expr, tags: u16) {
        if let Kind::Var(var) = e.kind {
            let ty = self.variable(var);
            let kept = ty.keep(tags);
            if kept.tags != ty.tags && !kept.is_bottom() {
                self.learn(var, kept);
            }
        }
    }

    /// Keeps what holds on both ways to a point.
    fn meet(&mut self, other: Facts) {
        let mut met = Facts::new();
        for (var, mut ty) in std::mem::take(&mut self.facts) {
            if let Some((_, theirs)) = other.iter().find(|(v, _)| *v == var) {
                ty.join(theirs);
                met.push((var, ty));
            }
        }
        self.facts = met;
    }

    /// Starts a loop: at its head, a variable is what it was before or what the body last made it. `rounds`: how often
    /// it goes around, if it counts them.
    fn enter_loop(&mut self, id: usize, body: &Block, rounds: Option<Num>) {
        let mut assigned = HashSet::default();
        assigned_in(body, &mut assigned);
        for (var, mut ty) in std::mem::take(&mut self.facts) {
            if assigned.contains(&var) {
                let loc = match self.carried.get(&(id, var)) {
                    Some(loc) => *loc,
                    None => {
                        let loc = self.new_loc();
                        self.carried.insert((id, var), loc);
                        loc
                    }
                };
                let before = ty.num;
                // Only of a number is the sum one that far away: a string may be any number, and `__add` may give one. And
                // nobody else may set the variable meanwhile.
                let counted = ty.only(NUM) && !self.hir.vars[var].captured;
                ty.join(&self.read(loc));
                if let (true, Some(rounds)) = (counted, rounds)
                    && let Some(all) = self.counted_to(var, before, rounds, body)
                {
                    ty.num = ty.num.within(all);
                }
            }
            self.facts.push((var, ty));
        }
        self.inside.push(id);
        self.loops += 1;
    }

    fn leave_loop(&mut self) {
        self.inside.pop();
        self.loops -= 1;
    }

    /// Stores into a variable: from here on it is known, and so it is where the loops around go back.
    fn set_variable(&mut self, var: VarId, ty: Ty, site: usize) {
        self.write(self.vars[var], &ty, site);
        for i in 0..self.inside.len() {
            if let Some(&loc) = self.carried.get(&(self.inside[i], var)) {
                self.join(loc, &ty);
            }
        }
        self.learn(var, ty);
    }

    /// Walks a block; false when control never leaves its end.
    fn block(&mut self, block: &Block) -> bool {
        self.find_births(block);
        let loops = self.loops;
        let mut falls = true;
        for (i, statement) in block.statements.iter().enumerate() {
            if let Stat::Label { .. } = statement {
                self.loops += 1;
            }
            falls = self.statement(statement);
            if !falls {
                // Labels further on may still be jumped to.
                let rest = &block.statements[i + 1..];
                if !rest.iter().any(|s| matches!(s, Stat::Label { .. })) {
                    break;
                }
                self.facts.clear();
            }
        }
        self.loops = loops;
        falls
    }

    /// Finds `local o = {...}` whose metatable is set before anything else sees `o`.
    fn find_births(&mut self, block: &Block) {
        for (i, statement) in block.statements.iter().enumerate() {
            let Stat::Local { vars, values } = statement else {
                continue;
            };
            let (
                [var],
                [
                    Expr {
                        kind: Kind::Table(_),
                        ..
                    },
                ],
            ) = (&vars[..], &values[..])
            else {
                continue;
            };
            for next in &block.statements[i + 1..] {
                let call = match next {
                    Stat::Call(call) => call,
                    Stat::Return(values, _) if values.len() == 1 => &values[0],
                    Stat::Assign {
                        targets, values, ..
                    } => {
                        let plain = targets.iter().all(|t| {
                            matches!(&t.kind, Kind::Index(o, k) if matches!(o.kind, Kind::Var(v) if v == *var)
                                && matches!(k.kind, Kind::Str(_)))
                        });
                        if plain && !values.iter().any(|v| mentions(v, *var)) {
                            continue;
                        }
                        break;
                    }
                    _ => break,
                };
                if let Kind::Call(callee, args) = &call.kind
                    && matches!(args.first(), Some(Expr { kind: Kind::Var(v), .. }) if v == var)
                    && !mentions(callee, *var)
                    && !args[1..].iter().any(|arg| mentions(arg, *var))
                {
                    self.births.insert(call.id);
                }
                break;
            }
        }
    }

    fn branch(&mut self, facts: &Facts, body: impl FnOnce(&mut Self) -> bool) -> Option<Facts> {
        self.facts = facts.clone();
        let falls = body(self);
        falls.then(|| std::mem::take(&mut self.facts))
    }

    fn statement(&mut self, statement: &Stat) -> bool {
        match statement {
            Stat::Call(call) => {
                let given = self.multi(call);
                // `error(...)`: nothing follows.
                return !given.diverges();
            }
            Stat::Local { vars, values } => {
                self.outcome = None;
                let given = self.list_of(values);
                let site = values.last().map_or(usize::MAX, |v| v.id);
                for (i, var) in vars.iter().enumerate() {
                    if self.hir.vars[*var].starts_nil {
                        continue;
                    }
                    self.set_variable(*var, given.get(i), site);
                    if let Some(value) = values.get(i).filter(|_| self.is_fixed(*var)) {
                        self.note_meaning(*var, value);
                    }
                }
                if let (
                    [
                        Expr {
                            kind: Kind::Call(callee, _),
                            ..
                        },
                    ],
                    Some(outcome),
                ) = (&values[..], self.outcome.take())
                    && self.types[callee.id]
                        .sole()
                        .is_some_and(builtins::is_protected)
                {
                    self.keep_outcome(vars, &outcome);
                }
            }
            Stat::Assign {
                targets, values, ..
            } => self.assign(targets, values),
            Stat::Do(body) => return self.block(body),
            Stat::While {
                condition,
                body,
                id,
                ..
            } => {
                self.enter_loop(*id, body, None);
                let before = self.facts.clone();
                let tested = self.expr(condition);
                if tested.has(!(NIL | ty::FALSE)) {
                    self.assume(condition, true);
                    let entered = self.facts.clone();
                    self.branch(&entered, |f| f.block(body));
                }
                self.leave_loop();
                self.facts = before;
                if !leaves(body) {
                    self.assume(condition, false);
                }
                // Without a `break` a loop on a true condition never ends.
                return tested.has(NIL | ty::FALSE) || tested.is_bottom() || leaves(body);
            }
            Stat::Repeat {
                body,
                condition,
                id,
                ..
            } => {
                self.enter_loop(*id, body, None);
                let before = self.facts.clone();
                if self.block(body) {
                    self.expr(condition);
                }
                self.leave_loop();
                self.facts = before;
            }
            Stat::If { arms, otherwise } => return self.conditional(arms, otherwise.as_ref()),
            Stat::NumericFor {
                var,
                range,
                body,
                id,
                ..
            } => {
                let bounds: Vec<Num> = range.iter().map(|e| self.number_of(e)).collect();
                let step = bounds.get(2).copied().unwrap_or(Num::of(1.0));
                let ty = Ty::num(Num::counted(bounds[0], bounds[1], step));
                let rounds = Num::rounds(bounds[0], bounds[1], step);
                self.note(*id, rounds);
                self.loop_body(&[*var], &[ty], body, (range[0].id, *id), Some(rounds));
            }
            Stat::GenericFor {
                vars,
                values,
                body,
                step,
                id,
                ..
            } => self.generic_for(vars, values, body, (*step, *id)),
            Stat::Return(values, _) => {
                let given = if values.len() == 1
                    && matches!(values[0].kind, Kind::Call(..) | Kind::Method(..))
                {
                    self.multi_tail(&values[0])
                } else {
                    self.list_of(values)
                };
                let site = values.last().map_or(usize::MAX, |v| v.id);
                if !given.diverges() {
                    self.returned(&given, site);
                }
                return false;
            }
            Stat::Break | Stat::Goto(_) => return false,
            Stat::Label { .. } => self.facts.clear(),
            Stat::Burn(_) => {}
        }
        true
    }

    fn loop_body(
        &mut self,
        vars: &[VarId],
        types: &[Ty],
        body: &Block,
        (site, id): (usize, usize),
        rounds: Option<Num>,
    ) {
        self.enter_loop(id, body, rounds);
        let before = self.facts.clone();
        for (var, ty) in vars.iter().zip(types) {
            self.set_variable(*var, ty.clone(), site);
        }
        if types.first().is_none_or(|ty| !ty.is_bottom()) {
            self.block(body);
        }
        self.leave_loop();
        self.facts = before;
    }

    fn conditional(&mut self, arms: &[(Expr, Block, u32)], otherwise: Option<&Block>) -> bool {
        let mut ends: Vec<Facts> = Vec::new();
        let mut open = true;
        for (condition, body, _) in arms {
            let tested = self.expr(condition);
            let before = self.facts.clone();
            if tested.has(!(NIL | ty::FALSE)) {
                self.assume(condition, true);
                let entered = std::mem::take(&mut self.facts);
                ends.extend(self.branch(&entered, |f| f.block(body)));
            }
            self.facts = before;
            if !tested.has(NIL | ty::FALSE) {
                open = false;
                break;
            }
            self.assume(condition, false);
        }
        if open {
            let entered = std::mem::take(&mut self.facts);
            match otherwise {
                Some(body) => ends.extend(self.branch(&entered, |f| f.block(body))),
                None => ends.push(entered),
            }
        }
        let Some(first) = ends.pop() else {
            return false;
        };
        self.facts = first;
        for end in ends {
            self.meet(end);
        }
        true
    }

    fn assign(&mut self, targets: &[Expr], values: &[Expr]) {
        let mut places = Vec::new();
        for target in targets {
            if let Kind::Index(o, k) = &target.kind {
                let place = (self.expr(o), self.expr(k));
                places.push(Some(place));
            } else {
                places.push(None);
            }
        }
        let given = self.list_of(values);
        if let ([target], [value]) = (targets, values) {
            self.note_step(target, value);
        }
        // Only the store shows that a target can be indexed.
        for target in targets {
            if let Kind::Index(o, _) = &target.kind {
                self.prove(o, INDEXED);
            }
        }
        let site = values.last().map_or(usize::MAX, |v| v.id);
        // The last is stored first: of a variable that is there twice, the first value stays.
        for (i, (target, place)) in targets.iter().zip(places).enumerate().rev() {
            let ty = given.get(i);
            // Different targets of one statement are different writes.
            match (&target.kind, place) {
                (Kind::Var(var), _) => self.set_variable(*var, ty, site),
                (Kind::Global(name), _) => {
                    let env = self.environment();
                    self.set_key(&env, &Ty::string(name), &ty, site);
                }
                (Kind::Index(_, key), Some((o, k))) => {
                    match values.get(i).and_then(|value| self.listed_by(key, value)) {
                        Some(from) if !k.is_bottom() => self.copy_fields(&o, &from, &k, &ty, site),
                        _ => self.set_key(&o, &k, &ty, site),
                    }
                }
                _ => unreachable!("the parser accepts no other target"),
            }
        }
    }

    /// Notes of a variable that always holds this value whether that is another variable's, or `type` of one.
    fn note_meaning(&mut self, var: VarId, value: &Expr) {
        if let Kind::Var(other) = value.kind
            && self.is_fixed(other)
        {
            let before = self.aliases.insert(var, other);
            if before != Some(other) {
                self.turn();
            }
        }
        let of = self.typed_variable(value).filter(|of| self.is_fixed(*of));
        let before = match of {
            Some(of) => self.kinds.insert(var, of),
            None => self.kinds.remove(&var),
        };
        if before != of {
            self.turn();
        }
    }

    /// Whether a variable always holds what it was declared with.
    fn is_fixed(&self, var: VarId) -> bool {
        self.hir.vars[var].writes == 0 && !self.hir.vars[var].starts_nil
    }

    /// The variable another is only a name of, or itself.
    fn origin(&self, e: &Expr) -> Option<VarId> {
        let Kind::Var(mut var) = e.kind else {
            return None;
        };
        while let Some(other) = self.aliases.get(&var) {
            var = *other;
        }
        Some(var)
    }

    /// The tables whose pairs a loop around lists, when a key and a value are those of its round.
    fn listed_by(&self, key: &Expr, value: &Expr) -> Option<Ty> {
        let (key, value) = (self.origin(key)?, self.origin(value)?);
        let listing = self
            .listings
            .iter()
            .find(|listing| listing.key == key && listing.value == value)?;
        Some(listing.tables.clone())
    }

    /// `to[key] = value` for the pairs of some tables: each of their fields becomes that field, of what was not ruled out
    /// for the value.
    fn copy_fields(&mut self, to: &Ty, from: &Ty, key: &Ty, value: &Ty, site: usize) {
        let owners = self.owners(to);
        if self.may_be_strange(to) || self.may_be_strange(from) {
            return self.set_key(to, key, value, site);
        }
        for owner in &owners {
            let metas = self.metas_of(*owner);
            if !self
                .handlers(&metas, "__newindex", site)
                .without(NIL)
                .is_bottom()
            {
                return self.set_key(to, key, value, site);
            }
        }
        let kept = |ty: &Ty| ty.keep(value.tags).without(NIL);
        let [mut elem, mut named, mut other, mut keys] = [const { Ty::BOTTOM }; 4];
        let mut fields: BTreeMap<Name, Ty> = BTreeMap::new();
        for f in self.classes_of(from) {
            // A field made later brings this function back.
            self.read(self.classes[f].all);
            let class = &self.classes[f];
            for (all, loc) in [
                (&mut elem, class.elem),
                (&mut named, class.named),
                (&mut other, class.other),
                (&mut keys, class.keys),
            ] {
                all.join(&self.read(loc));
            }
            for (name, loc) in self.classes[f].fields.clone() {
                let ty = kept(&self.read(loc));
                if !ty.is_bottom() {
                    fields.entry(name).or_default().join(&ty);
                }
            }
        }
        let [elem, named, other] = [elem, named, other].map(|ty| kept(&ty));
        let mut all = other.clone().or(&named);
        fields.values().for_each(|ty| _ = all.join(ty));
        for c in self.classes_of(to) {
            self.mark(c, Mark::Computed);
            if !named.is_bottom() {
                self.mark(c, Mark::Dynamic);
            }
            for (place, ty) in [
                (self.classes[c].elem, &elem),
                (self.classes[c].named, &named),
                (self.classes[c].other, &other),
            ] {
                self.write(place, ty, site);
            }
            self.join(self.classes[c].keys, &keys);
            self.join(self.classes[c].all, &all);
            for (name, ty) in &fields {
                let field = self.field(c, name);
                self.rewrite(field, Rewrite::Any);
                self.join(field, ty);
            }
        }
    }

    fn keep_outcome(&mut self, vars: &[VarId], (given, error): &(Many, Ty)) {
        let [ok, others @ ..] = vars else {
            return;
        };
        if self.is_fixed(*ok) {
            let failed = |i: usize| if i == 0 { error.clone() } else { Ty::NIL };
            let others = others
                .iter()
                .enumerate()
                .filter(|(_, var)| self.is_fixed(**var));
            let others = others
                .map(|(i, var)| (*var, [given.get(i), failed(i)]))
                .collect();
            self.outcomes.push(Outcome { ok: *ok, others });
        }
    }

    /// The tables the running function's globals are in.
    pub fn environment(&mut self) -> Ty {
        self.read(self.infos[self.cur].env)
    }

    fn generic_for(
        &mut self,
        vars: &[VarId],
        values: &[Expr],
        body: &Block,
        (site, id): (usize, usize),
    ) {
        let given = self.list_of(values);
        let (step, state, first) = (given.get(0), given.get(1), given.get(2));
        self.types[site] = step.clone();
        let control = self.read(self.vars[vars[0]]).or(&first);
        let mut results = self.call(&step, &Many::list(vec![state, control]), site, false);
        if let Some(first) = results.vals.first_mut() {
            *first = first.without(NIL);
        }
        let mut types: Vec<Ty> = (0..vars.len()).map(|i| results.get(i)).collect();
        types[0] = types[0].without(NIL);
        self.many.insert(site, results);
        let around = self.listings.len();
        let pairs = step.sole() == Some(builtins::builtin("_G", "next"));
        let items = step.sole() == Some(builtins::builtin("", "ipairs_aux"));
        if let (true, Some(value)) = (pairs || items, types.get_mut(1)) {
            // Only the end gives a nil value, with a nil key.
            *value = value.without(NIL);
        }
        if let (true, &[key, value, ..]) = (pairs, vars)
            && self.is_fixed(key)
            && self.is_fixed(value)
        {
            self.listings.push(Listing {
                key,
                value,
                tables: given.get(1).keep(TABLE),
            });
        }
        self.loop_body(vars, &types, body, (site, id), None);
        self.listings.truncate(around);
    }

    // --- conditions -----------------------------------------------------------------------------------------

    /// What a condition having held (or not) says of the variables in it.
    fn assume(&mut self, condition: &Expr, truthy: bool) {
        match &condition.kind {
            Kind::Var(var) => {
                let ty = self.variable(*var).when(truthy);
                self.learn(*var, ty);
                let of = self.outcomes.iter().find(|outcome| outcome.ok == *var);
                for (other, types) in of.map(|outcome| outcome.others.clone()).unwrap_or_default() {
                    let [ok, failed] = types;
                    self.learn(other, if truthy { ok } else { failed });
                }
            }
            Kind::Not(inner) => self.assume(inner, !truthy),
            Kind::And(a, b, _) if truthy => {
                self.assume(a, true);
                self.assume(b, true);
            }
            Kind::Or(a, b, _) if !truthy => {
                self.assume(a, false);
                self.assume(b, false);
            }
            Kind::Binary(op, a, b) => self.assume_comparison(*op, a, b, truthy),
            _ => {}
        }
    }

    fn assume_comparison(&mut self, op: BinOp, a: &Expr, b: &Expr, truthy: bool) {
        let equal = matches!((op, truthy), (BinOp::Eq, true) | (BinOp::Ne, false));
        if equal || matches!(op, BinOp::Eq | BinOp::Ne) {
            for (this, other) in [(a, b), (b, a)] {
                self.assume_equal(this, other, equal);
            }
            return;
        }
        // `a < b`, `a <= b` as such; the others by turning them around.
        let (low, high, strict) = match (op, truthy) {
            (BinOp::Lt, true) => (a, b, true),
            (BinOp::Le, true) => (a, b, false),
            (BinOp::Gt, true) => (b, a, true),
            (BinOp::Ge, true) => (b, a, false),
            (BinOp::Lt, false) => (b, a, false),
            (BinOp::Le, false) => (b, a, true),
            (BinOp::Gt, false) => (a, b, false),
            (BinOp::Ge, false) => (a, b, true),
            _ => return,
        };
        let (l, h) = (self.types[low.id].clone(), self.types[high.id].clone());
        if !l.only(NUM) || !h.only(NUM) || (!truthy && (l.num.nan || h.num.nan)) {
            return;
        }
        let gap = if strict && !l.num.frac && !h.num.frac {
            1.0
        } else {
            0.0
        };
        if let Kind::Var(var) = low.kind {
            let mut ty = l.clone();
            ty.num.hi = ty.num.hi.min(ty::below(h.num.hi, gap));
            ty.num.nan = false;
            self.narrow(var, ty);
        }
        if let Kind::Var(var) = high.kind {
            let mut ty = h;
            ty.num.lo = ty.num.lo.max(ty::above(l.num.lo, gap));
            ty.num.nan = false;
            self.narrow(var, ty);
        }
    }

    fn narrow(&mut self, var: VarId, ty: Ty) {
        if ty.num.lo <= ty.num.hi {
            self.learn(var, ty);
        }
    }

    fn assume_equal(&mut self, this: &Expr, other: &Expr, equal: bool) {
        if let Kind::Var(var) = this.kind {
            let (mine, theirs) = (self.variable(var), self.types[other.id].clone());
            if equal {
                let mut ty = mine.keep(theirs.tags);
                if let (true, Some(n)) = (theirs.only(NUM), theirs.num.constant()) {
                    ty.num = theirs.num;
                    // -0 equals 0, and stays what it is.
                    ty.num.neg_zero = n == 0.0 && mine.num.neg_zero;
                }
                self.learn(var, ty);
            } else if theirs.only(NIL) {
                self.learn(var, mine.without(NIL));
            }
        }
        // `type(x) == "..."`, or `kind == "..."` after `local kind = type(x)`.
        let of = if let Kind::Var(var) = this.kind {
            self.kinds.get(&var).copied()
        } else {
            self.typed_variable(this)
        };
        if let (Some(var), Kind::Str(name)) = (of, &other.kind) {
            let tags = tag_of(name);
            let ty = self.variable(var);
            self.learn(
                var,
                if equal {
                    ty.keep(tags)
                } else {
                    ty.without(tags)
                },
            );
        }
    }

    /// The variable `type(x)` asks about.
    fn typed_variable(&self, e: &Expr) -> Option<VarId> {
        let Kind::Call(callee, args) = &e.kind else {
            return None;
        };
        let [
            Expr {
                kind: Kind::Var(var),
                ..
            },
        ] = args[..]
        else {
            return None;
        };
        (self.types[callee.id].sole() == Some(builtins::builtin("_G", "type"))).then_some(var)
    }

    // --- expressions ----------------------------------------------------------------------------------------

    fn list_of(&mut self, values: &[Expr]) -> Many {
        let Some((last, first)) = values.split_last() else {
            return Many::none();
        };
        let mut vals: Vec<Ty> = first.iter().map(|e| self.expr(e)).collect();
        let tail = self.multi(last);
        let min = vals.len() + tail.min;
        vals.extend(tail.vals);
        Many {
            vals,
            min,
            rest: tail.rest,
        }
    }

    /// Every value of an expression.
    fn multi(&mut self, e: &Expr) -> Many {
        self.multi_inner(e, false)
    }

    /// Every value of an expression returned directly in tail position.
    fn multi_tail(&mut self, e: &Expr) -> Many {
        self.multi_inner(e, true)
    }

    fn multi_inner(&mut self, e: &Expr, tail: bool) -> Many {
        let given = match &e.kind {
            Kind::Dots => {
                let extra = self.read(self.infos[self.cur].extra);
                let info = &self.infos[self.cur];
                let (min, max) = (info.extra_min.min(RESULTS), info.extra_max);
                Many {
                    vals: vec![extra.clone(); if max <= RESULTS { max } else { min }],
                    min,
                    rest: (max > RESULTS).then_some(extra),
                }
            }
            Kind::Call(callee, args) => {
                let f = self.expr(callee);
                let given = self.list_of(args);
                self.prove(callee, CALLED);
                if let Some(Expr {
                    kind: Kind::Table(_),
                    id,
                    ..
                }) = args.first()
                {
                    self.first_args.insert(e.id, *id);
                }
                self.special_call(e, &f, args, given, tail)
            }
            Kind::Method(object, name, args) => {
                let o = self.expr(object);
                self.prove(object, INDEXED);
                let f = self.get_field(&o, name, e.id);
                let mut given = self.list_of(args);
                self.callees.insert(e.id, f.clone());
                given.vals.insert(0, o.without(NIL));
                given.min += 1;
                self.call_tail(&f, &given, e.id, false, tail)
            }
            _ => return Many::one(self.expr(e)),
        };
        self.types[e.id] = given.get(0);
        self.many.insert(e.id, given.clone());
        given
    }

    /// The type a variable has here.
    fn variable(&mut self, var: VarId) -> Ty {
        match self.facts.iter().find(|(v, _)| *v == var) {
            Some((_, ty)) => ty.clone(),
            None => self.read_variable(var, usize::MAX),
        }
    }

    pub fn number_of(&mut self, e: &Expr) -> Num {
        let ty = self.expr(e);
        if ty.has(STR) { Num::ANY } else { ty.num }
    }

    pub fn expr(&mut self, e: &Expr) -> Ty {
        let ty = self.type_of(e);
        self.types[e.id] = ty.clone();
        ty
    }

    fn type_of(&mut self, e: &Expr) -> Ty {
        match &e.kind {
            Kind::Nil => Ty::NIL,
            Kind::Bool(b) => Ty::bool(*b),
            Kind::Num(n) => Ty::num(Num::of(*n)),
            Kind::Str(s) => Ty::string(s),
            Kind::Dots | Kind::Call(..) | Kind::Method(..) => self.multi(e).get(0),
            Kind::One(inner) => self.multi(inner).get(0),
            Kind::Func(f) => {
                let env = self.environment();
                self.join(self.infos[*f].env, &env);
                Ty::obj(FUNCTION + *f as Obj)
            }
            Kind::Table(fields) => self.table(e.id, fields),
            Kind::Var(var) => {
                let known = self.facts.iter().any(|(v, _)| v == var);
                let ty = match known {
                    true => self.variable(*var),
                    false => self.read_variable(*var, e.id),
                };
                self.see(*var, &ty);
                ty
            }
            Kind::Global(name) => {
                let env = self.environment();
                self.get_field(&env, name, e.id)
            }
            Kind::Index(o, k) => {
                let (object, key) = (self.expr(o), self.expr(k));
                self.prove(o, INDEXED);
                self.get_key(&object, &key, e.id)
            }
            Kind::Binary(op, a, b) => self.binary(*op, a, b, e.id),
            Kind::And(a, b, _) | Kind::Or(a, b, _) => {
                let and = matches!(e.kind, Kind::And(..));
                let left = self.expr(a);
                let kept = left.when(!and);
                if left.when(and).is_bottom() && !left.is_bottom() {
                    return kept;
                }
                let before = self.facts.clone();
                self.assume(a, and);
                let right = self.expr(b);
                self.facts = before;
                kept.or(&right)
            }
            Kind::Concat(parts) => {
                let types: Vec<Ty> = parts.iter().map(|part| self.expr(part)).collect();
                parts
                    .iter()
                    .for_each(|part| self.prove(part, NUM | STR | TABLE | ty::USER));
                self.concat(&types, e.id)
            }
            Kind::Not(a) => {
                let a = self.expr(a);
                let falsy = NIL | ty::FALSE;
                Ty::tags(
                    if a.has(falsy) { ty::TRUE } else { 0 }
                        | if a.has(!falsy) { ty::FALSE } else { 0 },
                )
            }
            Kind::Neg(a) => {
                let a = self.expr(a);
                let mut ty = self.meta_call(&[&a], "__unm", &[&a, &a], e.id);
                if a.has(NUM) {
                    ty.join(&Ty::num(-a.num));
                }
                if a.has(STR) {
                    ty.join(&Ty::num(Num::ANY));
                }
                ty
            }
            Kind::Len(a) => {
                let a = self.expr(a);
                self.measure(&a);
                let mut ty = Ty::BOTTOM;
                if a.has(STR | TABLE) {
                    ty.join(&Ty::int(0.0, 4_294_967_295.0));
                }
                if a.has(ty::USER) {
                    ty.join(&self.meta_call(&[&a.keep(ty::USER)], "__len", &[&a, &Ty::NIL], e.id));
                }
                ty
            }
        }
    }

    fn concat(&mut self, parts: &[Ty], site: usize) -> Ty {
        if let Some(text) = joined(parts) {
            return Ty::string(&text.into());
        }
        // Anything else is an error, or has a metamethod.
        if !parts.iter().any(|part| part.has(TABLE | ty::USER)) {
            let fails = parts.iter().any(|part| !part.has(STR | NUM));
            // Which of its modules a program loads so matters to one that may load others.
            let known = self.strangers.as_ref().and_then(|_| all_joined(parts));
            return match known {
                _ if fails => Ty::BOTTOM,
                Some(texts) => texts,
                None => beginning(parts),
            };
        }
        let mut right = parts[parts.len() - 1].clone();
        for left in parts[..parts.len() - 1].iter().rev() {
            let mut text = prefixed(left, &right);
            if left.has(TABLE | ty::USER) || right.has(TABLE | ty::USER) {
                let given = self.meta_call(&[left, &right], "__concat", &[left, &right], site);
                if given.has(STR) && given.stems().is_none() {
                    // A metamethod may give any string. What the others begin with is still worth to know.
                    text = text.among_others();
                }
                text.join(&given);
            }
            right = text;
        }
        right
    }

    fn table(&mut self, site: usize, fields: &[Field]) -> Ty {
        let c = self.class_at(site);
        let mut born = HashSet::default();
        for (i, field) in fields.iter().enumerate() {
            match field {
                Field::Item(value) if i + 1 == fields.len() && value.is_multi() => {
                    let given = self.multi(value);
                    let c = self.class(c);
                    let elem = self.classes[c].elem;
                    for ty in given.vals.iter().chain(&given.rest) {
                        self.write(elem, ty, value.id);
                    }
                }
                Field::Item(value) => {
                    let ty = self.expr(value);
                    let c = self.class(c);
                    self.write(self.classes[c].elem, &ty, value.id);
                }
                Field::Keyed(key, value) => {
                    let (k, v) = (self.expr(key), self.expr(value));
                    if let (Some(name), false) = (k.one_string(), v.has(NIL)) {
                        born.insert(name.clone());
                    }
                    let c = self.class(c);
                    self.set_own(c, &k, &v, value.id);
                }
            }
        }
        let c = self.class(c);
        let keyed_count = fields
            .iter()
            .filter(|f| matches!(f, Field::Keyed(_, _)))
            .count();
        let init_cap = if keyed_count == 0 {
            0
        } else {
            keyed_count
                .next_power_of_two()
                .max(4)
                .min(u16::MAX as usize) as u16
        };
        self.bear(c, born);
        let class = &mut self.classes[c];
        // Only one that every constructor has.
        if !class.shared {
            class.init_cap = init_cap;
        } else if class.init_cap != init_cap {
            class.init_cap = 0;
        }
        Ty::obj(c as Obj)
    }

    fn binary(&mut self, op: BinOp, a: &Expr, b: &Expr, site: usize) -> Ty {
        let (x, y) = (self.expr(a), self.expr(b));
        if x.is_bottom() || y.is_bottom() {
            return Ty::BOTTOM;
        }
        if !matches!(op, BinOp::Eq | BinOp::Ne) {
            [a, b]
                .into_iter()
                .for_each(|e| self.prove(e, NUM | STR | TABLE | ty::USER));
        }
        match op {
            BinOp::Eq | BinOp::Ne => {
                self.compared(&x, &y, "__eq", site);
                return equality(&x, &y, op == BinOp::Eq);
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                for (l, r) in [(&x, &y), (&y, &x)] {
                    self.compared(l, r, "__lt", site);
                    self.compared(l, r, "__le", site);
                }
                return order(op, &x, &y);
            }
            _ => {}
        }
        let (event, apply): (_, fn(Num, Num) -> Num) = match op {
            BinOp::Add => ("__add", Num::add),
            BinOp::Sub => ("__sub", Num::sub),
            BinOp::Mul => ("__mul", Num::mul),
            BinOp::Div => ("__div", Num::div),
            BinOp::Mod => ("__mod", Num::modulo),
            _ => ("__pow", Num::pow),
        };
        let mut ty = self.meta_call(&[&x, &y], event, &[&x, &y], site);
        if x.has(NUM | STR) && y.has(NUM | STR) {
            let number = |ty: &Ty| if ty.has(STR) { Num::ANY } else { ty.num };
            // `x * x` is no product of different signs.
            let same = matches!((&a.kind, &b.kind), (Kind::Var(v), Kind::Var(w)) if v == w)
                && op == BinOp::Mul;
            let n = match same {
                true => number(&x).pow(Num::of(2.0)),
                false => apply(number(&x), number(&y)),
            };
            ty.join(&Ty::num(n));
        }
        ty
    }
}

/// Whether a table whose metatable has such a `__mode` lets go of its keys (`k`) or values (`v`).
fn takes(mode: &Ty, of: &[u8]) -> bool {
    let all = mode.strings();
    let weak = |mode: &Name| mode.iter().any(|kind| of.contains(kind));
    mode.has(STR) && all.is_none_or(|all| all.iter().any(weak))
}

/// `==` or `~=` of types that can or cannot be equal.
fn equality(x: &Ty, y: &Ty, eq: bool) -> Ty {
    let shared = x.tags & y.tags;
    let (mut may, mut must) = (shared != 0, false);
    if shared == NUM && (x.num.hi < y.num.lo || y.num.hi < x.num.lo) {
        may = false;
    }
    if shared == STR
        && let (Some(a), Some(b)) = (x.strings(), y.strings())
    {
        may = a.iter().any(|s| b.contains(s));
        must = a.len() == 1 && a == b && x.only(STR) && y.only(STR);
    }
    must |= x.only(NIL) && y.only(NIL);
    match (may, must) {
        (false, _) => Ty::bool(!eq),
        (_, true) => Ty::bool(eq),
        _ => Ty::BOOL,
    }
}

/// `<`, `<=`, `>` or `>=` of types whose order may be known.
fn order(op: BinOp, x: &Ty, y: &Ty) -> Ty {
    let (x, y) = if matches!(op, BinOp::Gt | BinOp::Ge) {
        (y, x)
    } else {
        (x, y)
    };
    let strict = matches!(op, BinOp::Lt | BinOp::Gt);
    if let (Some(a), Some(b)) = (x.one_string(), y.one_string()) {
        return Ty::bool(if strict { a < b } else { a <= b });
    }
    if x.only(NUM) && y.only(NUM) && !x.num.nan && !y.num.nan {
        let (a, b) = (x.num, y.num);
        if a.hi < b.lo || (!strict && a.hi <= b.lo) {
            return Ty::bool(true);
        }
        if a.lo > b.hi || (strict && a.lo >= b.hi) {
            return Ty::bool(false);
        }
    }
    Ty::BOOL
}

/// The constant string a concatenation always gives.
fn joined(parts: &[Ty]) -> Option<Vec<u8>> {
    let mut text = Vec::new();
    for part in parts {
        match part.one_string() {
            Some(s) => text.extend_from_slice(s),
            None if part.only(NUM) => {
                text.extend_from_slice(
                    luagee_core::number::format(part.num.constant()?).as_bytes(),
                );
            }
            None => return None,
        }
    }
    (text.len() <= 1 << 12).then_some(text)
}

/// The strings a concatenation gives, when those of its parts are few and known.
fn all_joined(parts: &[Ty]) -> Option<Ty> {
    let mut texts = vec![Ty::string(&Name::from(&b""[..]))];
    for part in parts {
        let ends: Vec<Ty> = match part.strings() {
            Some(names) if part.only(STR) => names.iter().map(Ty::string).collect(),
            _ => vec![part.clone()],
        };
        if texts.len() * ends.len() > JOINED {
            return None;
        }
        texts = texts
            .iter()
            .flat_map(|text| ends.iter().map(move |end| [text.clone(), end.clone()]))
            .map(|pair| Some(Ty::string(&joined(&pair)?.into())))
            .collect::<Option<_>>()?;
    }
    let mut all = Ty::BOTTOM;
    texts.iter().for_each(|text| {
        all.join(text);
    });
    Some(all)
}

/// The strings a concatenation of several parts gives, by what they begin with.
fn beginning(parts: &[Ty]) -> Ty {
    let constant = parts
        .iter()
        .take_while(|part| part.one_string().is_some())
        .count();
    match joined(&parts[..constant]) {
        Some(stem) if constant > 0 => Ty::starting_with(stem.into()),
        // A number's text begins like none of the strings it might be instead.
        _ if !parts[0].only(STR) => Ty::STR,
        _ => Ty {
            strs: None,
            stems: parts[0].likely_stems().map(Into::into),
            ..parts[0].clone()
        },
    }
}

/// The strings that `..` makes of two values without a metamethod, by what they begin with.
fn prefixed(left: &Ty, right: &Ty) -> Ty {
    let (left, right) = (left.keep(STR | NUM), right.keep(STR | NUM));
    let Some(starts) = left.likely_stems().filter(|_| left.only(STR)) else {
        // A number's text begins like none of the strings it might be instead.
        return Ty::STR;
    };
    let ends = right
        .likely_stems()
        .filter(|_| right.unsure || right.only(STR));
    let (ends, unsure) = match (left.strings(), ends) {
        // All of the left one is known, so what comes after it is the beginning of the right one.
        (Some(_), Some(ends)) => (ends, right.unsure),
        _ => (&[Name::from(&b""[..])][..], left.unsure),
    };
    let mut all = Ty::BOTTOM;
    for (start, end) in starts
        .iter()
        .flat_map(|start| ends.iter().map(move |end| (start, end)))
    {
        let text = Ty::starting_with([&start[..], &end[..]].concat().into());
        all.join(&if unsure { text.among_others() } else { text });
    }
    all
}

/// The kinds `type` names so.
fn tag_of(name: &[u8]) -> u16 {
    match name {
        b"nil" => NIL,
        b"boolean" => ty::BOOL,
        b"number" => NUM,
        b"string" => STR,
        b"table" => TABLE,
        b"function" => FUNC,
        b"userdata" => ty::USER,
        b"thread" => ty::THREAD,
        _ => 0,
    }
}

fn mentions(e: &Expr, var: VarId) -> bool {
    let mut found = matches!(e.kind, Kind::Var(v) if v == var) || matches!(e.kind, Kind::Func(_));
    e.children(&mut |child| found |= mentions(child, var));
    found
}

/// The variables a block assigns.
pub fn assigned_in(block: &Block, out: &mut HashSet<VarId>) {
    for statement in &block.statements {
        if let Stat::Assign { targets, .. } = statement {
            out.extend(targets.iter().filter_map(|t| match t.kind {
                Kind::Var(var) => Some(var),
                _ => None,
            }));
        }
        statement.blocks(&mut |inner| assigned_in(inner, out));
    }
}

/// Whether a block has a `break` of the loop it is the body of, or a jump that may leave it.
pub fn leaves(block: &Block) -> bool {
    block.statements.iter().any(|statement| match statement {
        Stat::Break | Stat::Goto(_) => true,
        Stat::While { body, .. }
        | Stat::Repeat { body, .. }
        | Stat::NumericFor { body, .. }
        | Stat::GenericFor { body, .. } => jumps(body),
        _ => {
            let mut found = false;
            statement.blocks(&mut |inner| found |= leaves(inner));
            found
        }
    })
}

fn jumps(block: &Block) -> bool {
    block.statements.iter().any(|statement| {
        let mut found = matches!(statement, Stat::Goto(_));
        statement.blocks(&mut |inner| found |= jumps(inner));
        found
    })
}

/// Whether a block can return from its function, or jump past what follows it.
pub fn returns(block: &Block) -> bool {
    block.statements.iter().any(|statement| {
        let mut found = matches!(statement, Stat::Return(..) | Stat::Goto(_));
        statement.blocks(&mut |inner| found |= returns(inner));
        found
    })
}
