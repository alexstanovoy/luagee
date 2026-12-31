//! Walks that need not be repeated. A descending pass finds every place anew from what the pass before left in it, and
//! the later ones change few places: most walks would do again just what they did.
//!
//! So a walk of such a pass leaves a record of what it went by, and of each thing it did that a pass starts without. The
//! next pass does those things again in the walk's place, unless something that the walk went by is no longer so. All
//! functions have their turns in the same order as if each were walked, and find the same. See [`Repetition`] for the
//! ways to check that.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use super::super::hir::{FuncId, Name};
use super::super::map::{HashMap, HashSet, Quick};
use super::super::set::Set;
use super::super::ty::Ty;
use super::{Caller, ClassId, Failure, Flow, LocId};

/// What a descending pass does about a function whose walk would go by the same as its last one did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repetition {
    /// The deeds of that walk, without another.
    Perform,
    /// Another walk, which must do the same deeds.
    Check,
    /// Another walk, as of every function in every pass.
    Walk,
}

impl Default for Repetition {
    /// Builds with debug assertions check.
    fn default() -> Repetition {
        match cfg!(debug_assertions) {
            true => Repetition::Check,
            false => Repetition::Perform,
        }
    }
}

/// The walks of the pass before, and what became of what they went by.
#[derive(Default)]
pub(super) struct Replay {
    /// Of the walk under way, in a descending pass.
    recorder: Option<Recorder>,
    /// By function: its last walk since these passes began.
    records: Vec<Option<Record>>,
    types: Types,
    /// The places that the pass before changed.
    changed: Vec<bool>,
    /// How often these passes found something in a place that the one before had left empty, or the other way around.
    fillings: usize,
    /// How often anything else changed that walks go by and no pass begins anew, such as how many values a function
    /// returns.
    turns: usize,
}

impl Replay {
    pub(super) fn has_no_records(&self) -> bool {
        self.records.is_empty()
    }
}

/// The types that records name, most of them many times.
#[derive(Default)]
pub(super) struct Types(HashMap<u64, Rc<Ty>>);

#[derive(Default)]
struct Recorder {
    record: Record,
    questions: HashSet<(Question, bool)>,
    /// The last deed that concerns each thing: the same one again would change nothing.
    last: HashMap<(u8, u32), usize>,
}

/// There are many: none has more in it than it needs.
#[derive(Debug, Default, PartialEq)]
struct Record {
    deeds: Vec<Deed>,
    /// The places it read.
    reads: Vec<u32>,
    classes: Vec<(u32, Ways)>,
    asked: Vec<(Question, bool)>,
    /// Whether the function ran once.
    once: bool,
    /// The fillings there were, if it went by which places are empty.
    fillings: Option<usize>,
    /// The turns there were when it began.
    turns: usize,
    /// It went by what is not in here.
    is_partial: bool,
}

/// What a walk goes by of a class besides its places; see [`super::Class`].
#[derive(Clone, Debug, PartialEq)]
struct Ways {
    once: bool,
    was_bare: bool,
    born: Rc<HashSet<Name>>,
}

/// What a walk asks besides, by expression and place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Question {
    /// Whether the place was written before the expression reads it, or not yet.
    Set(u32, u32),
    Untouched(u32, u32),
    /// Whether this pass has found something in the place so far.
    Filled(u32),
}

/// What a walk does to what each pass finds anew.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Deed {
    Join(u32, Rc<Ty>),
    /// The same, from an expression.
    Write(u32, u32, Rc<Ty>),
    Rewrite(u32, Rewrite),
    See(u32, Rc<Ty>),
    Call(u32, Box<Caller>),
    Escape(u32),
    Mark(u32, Mark),
    SetOnce(u32, bool),
    Bear(u32, Rc<HashSet<Name>>),
    Visit(u32, Visit),
    HandOver(Set),
    Fail(Box<Failure>),
}

const _: () = assert!(size_of::<Deed>() <= 24);

/// Which places count as written more than once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Rewrite {
    Any,
    /// One that was written.
    Written,
    /// One whose only write is that of an expression.
    WrittenAt(u32),
}

/// What code does with the tables of a class; see [`super::Class`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Mark {
    Bare,
    NeedsMeta,
    Listed,
    Measured,
    Dynamic,
    Computed,
}

/// What an expression does or lets happen; see [`super::strangers::Strangers`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Visit {
    HostCall,
    /// Strangers may run there; and the running code may call one.
    Site,
    Meeting,
    Pause,
    Creation,
    Store,
    Untold,
}

/// The number of a place, a class, a function or an expression in a record. There may be no expression.
pub(super) fn short(number: usize) -> u32 {
    let short = u32::try_from(number).unwrap_or(u32::MAX);
    debug_assert!(long(short) == number);
    short
}

fn long(number: u32) -> usize {
    match number {
        u32::MAX => usize::MAX,
        _ => number as usize,
    }
}

impl Types {
    pub(super) fn share(&mut self, ty: &Ty) -> Rc<Ty> {
        let known = self
            .0
            .entry(digest(ty))
            .or_insert_with(|| Rc::new(ty.clone()));
        if **known != *ty {
            // Two types with one digest take turns.
            *known = Rc::new(ty.clone());
        }
        known.clone()
    }
}

fn digest(ty: &Ty) -> u64 {
    let mut state = Quick::default();
    let num = ty.num;
    (ty.tags, num.lo.to_bits(), num.hi.to_bits()).hash(&mut state);
    (num.frac, num.neg_zero, num.nan, num.far).hash(&mut state);
    (ty.objs.as_ref().map(Set::id), &ty.strs).hash(&mut state);
    (&ty.stems, ty.unsure, ty.own_thread).hash(&mut state);
    state.finish()
}

impl Deed {
    /// What it concerns.
    fn thing(&self) -> (u8, u32) {
        match self {
            Deed::Join(loc, _) | Deed::Write(loc, ..) | Deed::Rewrite(loc, _) => (0, *loc),
            Deed::See(var, _) => (1, *var),
            Deed::Call(f, _) => (2, *f),
            Deed::Escape(f) => (3, *f),
            Deed::SetOnce(c, _) => (4, *c),
            Deed::Bear(c, _) => (5, *c),
            Deed::HandOver(set) => (6, set.id()),
            Deed::Fail(failure) => (7, short(failure.site)),
            Deed::Visit(site, visit) => (8 + *visit as u8, *site),
            Deed::Mark(c, mark) => (16 + *mark as u8, *c),
        }
    }
}

impl Recorder {
    fn note(&mut self, deed: Deed) {
        let deeds = &mut self.record.deeds;
        let last = self.last.entry(deed.thing()).or_insert(deeds.len());
        if deeds.get(*last) != Some(&deed) {
            *last = deeds.len();
            deeds.push(deed);
        }
    }

    fn done(self) -> Record {
        let mut record = self.record;
        record.deeds.shrink_to_fit();
        record.reads.shrink_to_fit();
        record.classes.shrink_to_fit();
        record.asked.shrink_to_fit();
        record
    }
}

impl Flow<'_> {
    /// Begins with no records: other passes than descending ones went before, or come next.
    pub(super) fn forget_walks(&mut self) {
        self.replay = Replay::default();
    }

    /// Notes which places the pass before changed, by what it went by itself.
    pub(super) fn find_changed(&mut self) {
        if self.replay.has_no_records() {
            return;
        }
        self.replay.changed.clear();
        for (place, old) in self.locs.iter().zip(&self.old) {
            self.replay.changed.push(place.ty != *old);
            self.replay.fillings += usize::from(place.ty.is_bottom() && !old.is_bottom());
        }
    }

    /// Notes that something changed that walks go by, for good.
    pub(super) fn turn(&mut self) {
        self.replay.turns += 1;
    }

    /// Notes that a place is no longer empty.
    pub(super) fn note_filling(&mut self, loc: LocId) {
        if self.descending && self.old[loc].is_bottom() {
            self.replay.fillings += 1;
        }
    }

    /// Notes that the walk under way goes by something that nobody keeps track of.
    pub(super) fn go_unrecorded(&mut self) {
        if let Some(recorder) = &mut self.replay.recorder {
            recorder.record.is_partial = true;
        }
    }

    pub(super) fn record(&mut self, deed: impl FnOnce(&mut Types) -> Deed) {
        if let Some(recorder) = &mut self.replay.recorder {
            recorder.note(deed(&mut self.replay.types));
        }
    }

    pub(super) fn note_read(&mut self, loc: LocId) {
        if let Some(recorder) = &mut self.replay.recorder {
            let place = &mut self.locs[loc];
            if std::mem::replace(&mut place.read_in, self.walks) != self.walks {
                recorder.record.reads.push(short(loc));
            }
        }
    }

    /// Notes that the walk goes by what is known of a class besides its places.
    pub(super) fn note_class(&mut self, c: ClassId) {
        if let Some(recorder) = &mut self.replay.recorder {
            let class = &mut self.classes[c];
            if std::mem::replace(&mut class.read_in, self.walks) != self.walks {
                recorder.record.classes.push((short(c), class.ways()));
            }
        }
    }

    /// Whether this pass has found something in a place so far, or the one before did.
    pub(super) fn is_ever_filled(&mut self, loc: LocId) -> bool {
        if let Some(recorder) = &mut self.replay.recorder {
            let fillings = self.replay.fillings;
            recorder.record.fillings.get_or_insert(fillings);
        }
        !self.locs[loc].ty.is_bottom() || (self.descending && !self.old[loc].is_bottom())
    }

    pub(super) fn ask(&mut self, question: Question) -> bool {
        let told = self.answer(self.cur, question);
        if let (Question::Set(_, loc), true) = (question, told) {
            self.order.rely_on(long(loc));
        }
        if let Some(recorder) = &mut self.replay.recorder
            && recorder.questions.insert((question, told))
        {
            recorder.record.asked.push((question, told));
        }
        told
    }

    fn answer(&self, f: FuncId, question: Question) -> bool {
        match question {
            Question::Set(site, loc) => self.order.is_written(f, long(site), long(loc)),
            Question::Untouched(site, loc) => self.order.is_untouched(f, long(site), long(loc)),
            Question::Filled(loc) => !self.locs[long(loc)].ty.is_bottom(),
        }
    }

    /// A function's turn in a descending pass.
    pub(super) fn walk_or_repeat(&mut self, f: FuncId) {
        if self.repetition == Repetition::Walk {
            return self.walk(f);
        }
        if self.replay.records.len() <= f {
            self.replay.records.resize_with(self.infos.len(), || None);
        }
        let record = self.replay.records[f].take();
        let record = match record.filter(|record| self.is_current(f, record)) {
            Some(record) => {
                self.repeat(f, &record);
                record
            }
            None => self.walk_recorded(f),
        };
        self.replay.records[f] = Some(record);
    }

    /// Gives up the records of functions that had no turn in a pass: [`Replay::changed`] only tells of the last one.
    pub(super) fn keep_records(&mut self, walked: &[bool]) {
        for (f, record) in self.replay.records.iter_mut().enumerate() {
            if !walked.get(f).is_some_and(|walked| *walked) {
                *record = None;
            }
        }
    }

    /// Whether a walk would go by the same as the recorded one did.
    fn is_current(&self, f: FuncId, record: &Record) -> bool {
        let same_class = |(c, ways): &(u32, Ways)| self.classes[long(*c)].goes(ways);
        let same_answer = |(question, told): &(Question, bool)| self.answer(f, *question) == *told;
        !record.is_partial
            && record.turns == self.replay.turns
            && record.once == self.infos[f].once
            && record
                .fillings
                .is_none_or(|before| before == self.replay.fillings)
            && !record
                .reads
                .iter()
                .any(|loc| self.replay.changed[long(*loc)])
            && record.classes.iter().all(same_class)
            && record.asked.iter().all(same_answer)
    }

    fn walk_recorded(&mut self, f: FuncId) -> Record {
        self.replay.recorder = Some(Recorder {
            record: Record {
                once: self.infos[f].once,
                turns: self.replay.turns,
                ..Record::default()
            },
            ..Recorder::default()
        });
        self.walk(f);
        let recorder = self.replay.recorder.take();
        recorder.map(Recorder::done).unwrap_or_default()
    }

    fn repeat(&mut self, f: FuncId, record: &Record) {
        #[cfg(test)]
        {
            self.trial.repeated += 1;
        }
        if self.repetition == Repetition::Perform {
            record.deeds.iter().for_each(|deed| self.perform(deed));
        } else {
            let again = self.walk_recorded(f);
            assert_eq!(again, *record, "function {f} does the same again");
        }
        assert_eq!(
            self.replay.turns, record.turns,
            "function {f} changes nothing"
        );
    }

    fn perform(&mut self, deed: &Deed) {
        match deed {
            Deed::Join(loc, ty) => self.store(long(*loc), ty),
            Deed::Write(loc, site, ty) => self.store_at(long(*loc), ty, long(*site)),
            Deed::Rewrite(loc, which) => self.count_rewrite(long(*loc), *which),
            Deed::See(var, ty) => _ = self.seen[long(*var)].join(ty),
            Deed::Call(f, caller) => _ = self.add_caller(long(*f), **caller),
            Deed::Escape(f) => self.infos[long(*f)].escapes = true,
            Deed::Mark(c, mark) => *self.classes[long(*c)].marked(*mark) = true,
            Deed::SetOnce(c, once) => self.classes[long(*c)].once = *once,
            Deed::Bear(c, born) => self.classes[long(*c)].bear(born),
            Deed::Visit(site, visit) => self.add_visit(*visit, long(*site)),
            Deed::HandOver(set) => self.add_handed(set),
            Deed::Fail(failure) if self.failures.contains(failure) => {}
            Deed::Fail(failure) => self.failures.add(Failure::clone(failure)),
        }
    }
}

impl super::Class {
    fn ways(&self) -> Ways {
        Ways {
            once: self.once,
            was_bare: self.was_bare,
            born: self.born.clone(),
        }
    }

    fn goes(&self, ways: &Ways) -> bool {
        self.once == ways.once
            && self.was_bare == ways.was_bare
            && (Rc::ptr_eq(&self.born, &ways.born) || self.born == ways.born)
    }

    /// One of its constructors sets these fields. Of a class that stands for several, only what each does counts.
    pub(super) fn bear(&mut self, born: &Rc<HashSet<Name>>) {
        if !self.shared {
            self.born = born.clone();
        } else if self.born.iter().any(|name| !born.contains(name)) {
            Rc::make_mut(&mut self.born).retain(|name| born.contains(name));
        }
    }

    pub(super) fn marked(&mut self, mark: Mark) -> &mut bool {
        match mark {
            Mark::Bare => &mut self.bare,
            Mark::NeedsMeta => &mut self.needs_meta,
            Mark::Listed => &mut self.listed,
            Mark::Measured => &mut self.measured,
            Mark::Dynamic => &mut self.dynamic,
            Mark::Computed => &mut self.computed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::Folders;
    use super::super::super::hir::{Block, Hir};
    use super::*;

    #[test]
    fn a_function_that_was_not_reached_for_a_pass_is_walked_when_it_is_again() {
        let text = b"local function called() return 1 end local function caller() return called() end print(caller())";
        let mut hir = Hir::default();
        let main = hir.add_chunk(text, b"=main").expect("it parses");
        let inner = |f: &FuncId| hir.funcs[*f].parent == Some(main);
        let inner: Vec<FuncId> = (0..hir.funcs.len()).filter(inner).collect();
        let [called, caller] = inner[..] else {
            panic!("{inner:?} are two functions");
        };
        let mut folders = Folders::default();
        let mut flow = Flow::new(hir, main, &mut folders);
        flow.run();
        flow.descend();
        flow.descend();
        assert!(flow.infos[called].reached);
        assert!(flow.replay.records[called].is_some());

        flow.hir.funcs[caller].body = Rc::new(Block::default());
        flow.turn();
        // The first pass without the call finds that nobody makes it, and the second goes by that.
        flow.descend();
        assert!(!flow.infos[called].reached);
        flow.descend();
        assert!(flow.replay.records[caller].is_some());
        assert!(flow.replay.records[called].is_none());
    }

    #[test]
    fn what_is_known_for_good_makes_a_turn_when_it_changes_and_no_other_time() {
        let mut hir = Hir::default();
        let main = hir.add_chunk(b"local a = 1 local b = a print(b)", b"=main");
        let mut folders = Folders::default();
        let mut flow = Flow::new(hir, main.expect("it parses"), &mut folders);
        flow.meet_strangers(&[], false);
        let turns = |flow: &mut Flow<'_>, change: fn(&mut Flow<'_>)| {
            let before = flow.replay.turns;
            change(flow);
            flow.replay.turns - before
        };
        let load = |flow: &mut Flow<'_>| flow.note_known_source(7, flow.main);
        assert_eq!(turns(&mut flow, load), 1);
        assert_eq!(turns(&mut flow, load), 0);
        let walk = |flow: &mut Flow<'_>| flow.walk(flow.main);
        assert!(turns(&mut flow, walk) > 0);
        assert_eq!(turns(&mut flow, walk), 0);
        flow.aliases.clear();
        assert_eq!(turns(&mut flow, walk), 1);
    }
}
