//! Sets of tables and functions, each made once: two are equal when they are the same one, and the union of two that
//! met before is known. In a program whose tables all lead to one another the same large sets are joined all the time.
//!
//! A set is a group of tables and a group of functions. Each group is made once as well: most unions add to one of the
//! two only, so many sets share the other. A group is a list of its members, or a bitmap where that takes less memory.

use std::cell::{OnceCell, RefCell};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use super::map::HashMap;
use super::ty::{BUILTIN, FUNC, FUNCTION, HOST, Obj, TABLE, Ty};

/// Tables, functions, the library's and the host's: the highest bits of an object tell which of them it is.
const KINDS: usize = 4;
const KIND_SHIFT: u32 = FUNCTION.trailing_zeros();
const _: () = assert!(FUNCTION == 1 << KIND_SHIFT);
const _: () = assert!(BUILTIN == 2 << KIND_SHIFT);
const _: () = assert!(HOST == 3 << KIND_SHIFT);
/// The objects of one word of a bitmap.
const WORD: u32 = u64::BITS;
/// A list of so many objects takes no more memory than an empty bitmap.
const FEW: usize = size_of::<Bitmap>() / size_of::<Obj>();

#[derive(Clone)]
pub struct Set(Rc<Halves>);

struct Halves {
    id: u32,
    tables: Group,
    functions: Group,
    /// All members in one list, once somebody asked for that of a set that has both.
    listed: OnceCell<Box<[Obj]>>,
}

/// Some tables, or some functions.
#[derive(Clone)]
struct Group {
    id: u32,
    count: u32,
    form: Form,
}

/// The smaller of the two for its members: so equal groups have the same form.
#[derive(Clone)]
enum Form {
    List(Rc<[Obj]>),
    Bitmap(Rc<Bitmap>),
}

/// The numbers of the words that the objects of each kind take, from the first that has a member to the last.
type Spans = [Range<u32>; KINDS];

struct Bitmap {
    spans: Spans,
    /// Those of all kinds, one after another.
    words: Box<[u64]>,
    /// Its members in a list, once somebody asked for that.
    listed: OnceCell<Box<[Obj]>>,
}

#[derive(Default)]
struct Sets {
    count: u32,
    /// The groups that were made, and their numbers. Number 0 is that of nothing.
    lists: HashMap<Rc<[Obj]>, u32>,
    bitmaps: HashMap<Rc<Bitmap>, u32>,
    /// By the numbers of their tables and functions, and those of one object by that.
    known: HashMap<(u32, u32), Set>,
    single: HashMap<Obj, Set>,
    unions: HashMap<(u32, u32), Set>,
}

thread_local! {
    static SETS: RefCell<Sets> = RefCell::default();
}

impl PartialEq for Set {
    fn eq(&self, other: &Set) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for Set {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl Set {
    /// Gives up the sets of the last program.
    pub fn forget() {
        SETS.with_borrow_mut(|sets| *sets = Sets::default());
    }

    #[cfg(test)]
    pub fn count() -> u32 {
        SETS.with_borrow(|sets| sets.count)
    }

    /// The set of some objects, unless there are none.
    pub fn of(mut items: Vec<Obj>) -> Option<Set> {
        if let [one] = items[..] {
            return Some(SETS.with_borrow_mut(|sets| sets.single(one)));
        }
        items.sort_unstable();
        items.dedup();
        let halves = items.split_at(items.partition_point(|o| *o < FUNCTION));
        (!items.is_empty()).then(|| {
            SETS.with_borrow_mut(|sets| {
                let (tables, functions) = (sets.group(halves.0), sets.group(halves.1));
                sets.pair(tables, functions)
            })
        })
    }

    pub fn id(&self) -> u32 {
        self.0.id
    }

    pub fn len(&self) -> usize {
        self.0.tables.count as usize + self.0.functions.count as usize
    }

    /// Its members in order.
    pub fn iter(&self) -> impl Iterator<Item = Obj> + '_ {
        self.0.tables.iter().chain(self.0.functions.iter())
    }

    fn functions_from(&self, least: Obj) -> impl Iterator<Item = Obj> + '_ {
        self.0.functions.iter_from(least)
    }

    pub fn contains(&self, o: Obj) -> bool {
        let half = if o < FUNCTION {
            &self.0.tables
        } else {
            &self.0.functions
        };
        half.contains(o)
    }

    /// The same as a list, which is kept: [`Set::iter`] needs none.
    pub fn items(&self) -> &[Obj] {
        let (tables, functions) = (&self.0.tables, &self.0.functions);
        if functions.count == 0 {
            return tables.list();
        }
        if tables.count == 0 {
            return functions.list();
        }
        self.0.listed.get_or_init(|| self.iter().collect())
    }

    pub fn tables(&self) -> &[Obj] {
        self.0.tables.list()
    }

    /// Its functions as a list, which is kept: [`Ty::each_function`] needs none.
    pub fn functions(&self) -> &[Obj] {
        self.0.functions.list()
    }

    /// Library and host functions (`>= BUILTIN`).
    pub fn builtins(&self) -> &[Obj] {
        let functions = self.functions();
        &functions[functions.partition_point(|o| *o < BUILTIN)..]
    }

    /// The tables among them, and the functions.
    pub fn halves(&self) -> [Option<Set>; 2] {
        let (tables, functions) = (&self.0.tables, &self.0.functions);
        if functions.count == 0 {
            return [Some(self.clone()), None];
        }
        if tables.count == 0 {
            return [None, Some(self.clone())];
        }
        SETS.with_borrow_mut(|sets| {
            let nothing = sets.group(&[]);
            [
                Some(sets.pair(tables.clone(), nothing.clone())),
                Some(sets.pair(nothing, functions.clone())),
            ]
        })
    }

    /// The set with other tables for its own, as `rename` tells.
    pub fn with_tables(&self, rename: impl Fn(Obj) -> Obj) -> Set {
        let own = &self.0.tables;
        if own.iter().all(|table| rename(table) == table) {
            return self.clone();
        }
        let mut tables: Vec<Obj> = own.iter().map(rename).collect();
        tables.sort_unstable();
        tables.dedup();
        SETS.with_borrow_mut(|sets| {
            let tables = sets.group(&tables);
            sets.pair(tables, self.0.functions.clone())
        })
    }

    pub fn union(&self, other: &Set) -> Set {
        if self == other {
            return self.clone();
        }
        let key = (self.id().min(other.id()), self.id().max(other.id()));
        SETS.with_borrow_mut(|sets| {
            if let Some(known) = sets.unions.get(&key) {
                return known.clone();
            }
            let tables = sets.join(&self.0.tables, &other.0.tables);
            let functions = sets.join(&self.0.functions, &other.0.functions);
            let made = sets.pair(tables, functions);
            sets.unions.insert(key, made.clone());
            made
        })
    }
}

impl Sets {
    fn single(&mut self, o: Obj) -> Set {
        if let Some(known) = self.single.get(&o) {
            return known.clone();
        }
        let (own, nothing) = (self.group(&[o]), self.group(&[]));
        let set = match o {
            FUNCTION.. => self.pair(nothing, own),
            _ => self.pair(own, nothing),
        };
        self.single.insert(o, set.clone());
        set
    }

    /// The group of some objects in order.
    fn group(&mut self, items: &[Obj]) -> Group {
        // Most are no more than a few objects.
        if items.len() > FEW {
            let spans = spans_of(items);
            if is_smaller(&spans, items.len()) {
                let mut bitmap = Bitmap::empty(spans);
                items.iter().for_each(|o| bitmap.insert(*o));
                return self.bitmap(bitmap);
            }
        }
        if items.is_empty() {
            return Group {
                id: 0,
                count: 0,
                form: Form::List(Rc::default()),
            };
        }
        let (list, id) = match self.lists.get_key_value(items) {
            Some((list, id)) => (list.clone(), *id),
            None => {
                let (list, id) = (Rc::from(items), self.next_group());
                self.lists.insert(Rc::clone(&list), id);
                (list, id)
            }
        };
        Group {
            id,
            count: list.len() as u32,
            form: Form::List(list),
        }
    }

    fn bitmap(&mut self, bitmap: Bitmap) -> Group {
        let (bitmap, id) = match self.bitmaps.get_key_value(&bitmap) {
            Some((bitmap, id)) => (bitmap.clone(), *id),
            None => {
                let (bitmap, id) = (Rc::new(bitmap), self.next_group());
                self.bitmaps.insert(Rc::clone(&bitmap), id);
                (bitmap, id)
            }
        };
        Group {
            id,
            count: bitmap.count() as u32,
            form: Form::Bitmap(bitmap),
        }
    }

    fn next_group(&self) -> u32 {
        (self.lists.len() + self.bitmaps.len()) as u32 + 1
    }

    fn pair(&mut self, tables: Group, functions: Group) -> Set {
        let key = (tables.id, functions.id);
        if let Some(known) = self.known.get(&key) {
            return known.clone();
        }
        debug_assert!(tables.iter().all(|o| o < FUNCTION));
        debug_assert!(functions.iter().all(|o| o >= FUNCTION));
        self.count += 1;
        let set = Set(Rc::new(Halves {
            id: self.count,
            tables,
            functions,
            listed: OnceCell::new(),
        }));
        self.known.insert(key, set.clone());
        set
    }

    fn join(&mut self, a: &Group, b: &Group) -> Group {
        if b.is_within(a) {
            return a.clone();
        }
        if a.is_within(b) {
            return b.clone();
        }
        let most = a.count as usize + b.count as usize;
        if most > FEW {
            let (own, others) = (a.spans(), b.spans());
            let spans = std::array::from_fn(|kind| hull(&own[kind], &others[kind]));
            if is_smaller(&spans, most) {
                let mut all = Bitmap::empty(spans);
                all.add(&a.form);
                all.add(&b.form);
                if is_smaller(&all.spans, all.count()) {
                    return self.bitmap(all);
                }
            }
        }
        let mut all: Vec<Obj> = a.iter().chain(b.iter()).collect();
        // Two lists in order, one after the other: a stable sort merges them.
        all.sort();
        all.dedup();
        self.group(&all)
    }
}

impl Group {
    fn list(&self) -> &[Obj] {
        match &self.form {
            Form::List(list) => list,
            Form::Bitmap(bitmap) => bitmap.listed.get_or_init(|| self.iter().collect()),
        }
    }

    fn iter(&self) -> impl Iterator<Item = Obj> + '_ {
        self.iter_from(0)
    }

    /// The members from `least` on, which is the first object of some kind: a bitmap leaves out whole kinds only.
    fn iter_from(&self, least: Obj) -> impl Iterator<Item = Obj> + '_ {
        let (list, bitmap) = match &self.form {
            Form::List(list) => (&list[list.partition_point(|o| *o < least)..], None),
            Form::Bitmap(bitmap) => {
                debug_assert_eq!(least & ((1 << KIND_SHIFT) - 1), 0);
                (&[][..], Some(bitmap))
            }
        };
        let kind = (least >> KIND_SHIFT) as usize;
        let bits = bitmap
            .into_iter()
            .flat_map(move |bitmap| bitmap.iter_from(kind));
        list.iter().copied().chain(bits)
    }

    fn spans(&self) -> Spans {
        match &self.form {
            Form::List(list) => spans_of(list),
            Form::Bitmap(bitmap) => bitmap.spans.clone(),
        }
    }

    fn contains(&self, o: Obj) -> bool {
        match &self.form {
            Form::List(list) => list.binary_search(&o).is_ok(),
            Form::Bitmap(bitmap) => bitmap.contains(o),
        }
    }

    fn is_within(&self, other: &Group) -> bool {
        if self.id == other.id {
            return true;
        }
        self.count < other.count
            && match (&self.form, &other.form) {
                (Form::Bitmap(own), Form::Bitmap(others)) => own.is_within(others),
                _ => self.iter().all(|o| other.contains(o)),
            }
    }
}

/// A bitmap is the same as another with the same members, whether they were ever listed or not.
impl PartialEq for Bitmap {
    fn eq(&self, other: &Bitmap) -> bool {
        self.spans == other.spans && self.words == other.words
    }
}

impl Eq for Bitmap {}

impl Hash for Bitmap {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.spans.hash(state);
        self.words.hash(state);
    }
}

/// The spans of some objects in order.
fn spans_of(items: &[Obj]) -> Spans {
    let mut spans = [const { 0..0 }; KINDS];
    for kind in items.chunk_by(|a, b| a >> KIND_SHIFT == b >> KIND_SHIFT) {
        if let [first, .., last] | [first @ last] = kind {
            spans[(first >> KIND_SHIFT) as usize] = first / WORD..last / WORD + 1;
        }
    }
    spans
}

/// The span from the first word of either to the last.
fn hull(a: &Range<u32>, b: &Range<u32>) -> Range<u32> {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.clone(),
        (_, true) => a.clone(),
        _ => a.start.min(b.start)..a.end.max(b.end),
    }
}

/// Whether a bitmap takes less memory than a list of so many objects.
fn is_smaller(spans: &Spans, count: usize) -> bool {
    let words: usize = spans.iter().map(ExactSizeIterator::len).sum();
    size_of::<Bitmap>() + words * size_of::<u64>() < count * size_of::<Obj>()
}

impl Bitmap {
    fn empty(spans: Spans) -> Bitmap {
        let words = spans.iter().map(ExactSizeIterator::len).sum();
        Bitmap {
            spans,
            words: vec![0; words].into(),
            listed: OnceCell::new(),
        }
    }

    /// Where a word is by its number, if it is in the span of its kind.
    fn find(&self, word: u32) -> Option<usize> {
        let kind = (word / (FUNCTION / WORD)) as usize;
        let span = &self.spans[kind];
        let before: usize = self.spans[..kind].iter().map(ExactSizeIterator::len).sum();
        span.contains(&word)
            .then(|| before + (word - span.start) as usize)
    }

    fn insert(&mut self, o: Obj) {
        let at = self.find(o / WORD).expect("the spans hold every member");
        self.words[at] |= 1 << (o % WORD);
    }

    fn contains(&self, o: Obj) -> bool {
        self.find(o / WORD)
            .is_some_and(|at| self.words[at] >> (o % WORD) & 1 != 0)
    }

    fn count(&self) -> usize {
        self.words
            .iter()
            .map(|bits| bits.count_ones() as usize)
            .sum()
    }

    /// The words of each kind, and the number of the first.
    fn runs(&self) -> impl Iterator<Item = (u32, &[u64])> {
        let mut rest = &self.words[..];
        self.spans.iter().map(move |span| {
            let (run, after) = rest.split_at(span.len());
            rest = after;
            (span.start, run)
        })
    }

    /// The members of a kind and of those after it.
    fn iter_from(&self, kind: usize) -> impl Iterator<Item = Obj> + '_ {
        self.runs().skip(kind).flat_map(|(first, run)| {
            let words = run.iter().zip(first..);
            words.flat_map(|(bits, word)| {
                let some = Some(*bits).filter(|bits| *bits != 0);
                let left = std::iter::successors(some, |bits| {
                    Some(bits & (bits - 1)).filter(|bits| *bits != 0)
                });
                left.map(move |bits| word * WORD + bits.trailing_zeros())
            })
        })
    }

    /// Adds members whose words are in its spans.
    fn add(&mut self, form: &Form) {
        let bitmap = match form {
            Form::List(list) => return list.iter().for_each(|o| self.insert(*o)),
            Form::Bitmap(bitmap) => bitmap,
        };
        for (first, run) in bitmap.runs().filter(|(_, run)| !run.is_empty()) {
            let at = self.find(first).expect("the spans hold every member");
            let own = &mut self.words[at..at + run.len()];
            own.iter_mut().zip(run).for_each(|(own, bits)| *own |= bits);
        }
    }

    fn is_within(&self, other: &Bitmap) -> bool {
        let mut kinds = self.runs().zip(&self.spans).zip(&other.spans);
        kinds.all(|(((first, run), own), span)| {
            // A span begins and ends with a word that has members.
            run.is_empty()
                || own.start >= span.start
                    && own.end <= span.end
                    && other.find(first).is_some_and(|at| {
                        let others = &other.words[at..at + run.len()];
                        run.iter().zip(others).all(|(own, bits)| own & !bits == 0)
                    })
        })
    }
}

/// What the analysis asks of types that large sets are in. The slices that [`Ty::functions`] and its like give of a
/// bitmap must be made first, and are kept.
impl Ty {
    /// A type whose only values are the members of a set.
    pub fn of_set(set: Option<Set>) -> Ty {
        let Some(set) = set else {
            return Ty::BOTTOM;
        };
        let tag = |half: &Group, tag| if half.count == 0 { 0 } else { tag };
        Ty {
            tags: tag(&set.0.tables, TABLE) | tag(&set.0.functions, FUNC),
            objs: Some(set),
            ..Ty::BOTTOM
        }
    }

    pub fn count_objects(&self) -> usize {
        self.objs.as_ref().map_or(0, Set::len)
    }

    /// [`Ty::single`] for a type that is likely to have many objects.
    pub fn sole(&self) -> Option<Obj> {
        if self.count_objects() == 1 {
            self.single()
        } else {
            None
        }
    }

    pub fn each_object(&self) -> impl Iterator<Item = Obj> + '_ {
        self.objs.iter().flat_map(Set::iter)
    }

    /// Its functions in order.
    pub fn each_function(&self) -> impl Iterator<Item = Obj> + '_ {
        self.functions_from(FUNCTION)
    }

    /// Library and host functions (`>= BUILTIN`).
    pub fn each_builtin(&self) -> impl Iterator<Item = Obj> + '_ {
        self.functions_from(BUILTIN)
    }

    /// Host functions alone.
    pub fn each_of_host(&self) -> impl Iterator<Item = Obj> + '_ {
        self.functions_from(HOST)
    }

    fn functions_from(&self, least: Obj) -> impl Iterator<Item = Obj> + '_ {
        self.objs
            .iter()
            .flat_map(move |set| set.functions_from(least))
    }

    pub fn has_function(&self, o: Obj) -> bool {
        o >= FUNCTION && self.objs.as_ref().is_some_and(|set| set.contains(o))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// Numbers that look random and are the same in every run.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, bound: u32) -> u32 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mixed = (self.0 ^ self.0 >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            ((mixed ^ mixed >> 27) >> 32) as u32 % bound
        }

        /// Members of some of the four kinds: a few or many, close together or far apart.
        fn objects(&mut self) -> BTreeSet<Obj> {
            let mut all = BTreeSet::new();
            for kind in [0, FUNCTION, BUILTIN, HOST] {
                let count = [0, 1, 5, 60, 700][self.below(5) as usize];
                let width = [64, 130, 1000, 1 << 20][self.below(4) as usize];
                let first = [0, 63, 64, 777][self.below(4) as usize];
                all.extend((0..count).map(|_| kind + first + self.below(width)));
            }
            all
        }
    }

    fn set(items: &BTreeSet<Obj>) -> Set {
        Set::of(items.iter().copied().collect()).expect("not empty")
    }

    fn is_bitmap(group: &Group) -> bool {
        matches!(group.form, Form::Bitmap(_))
    }

    fn some_sets(seed: u64) -> Vec<BTreeSet<Obj>> {
        let mut dice = Dice(seed);
        let sets = (0..60).map(|_| dice.objects());
        sets.filter(|items| !items.is_empty()).collect()
    }

    fn check(set: &Set, model: &BTreeSet<Obj>) {
        let items: Vec<Obj> = model.iter().copied().collect();
        assert_eq!(set.iter().collect::<Vec<_>>(), items);
        assert_eq!(set.items(), items);
        assert_eq!(set.len(), items.len());
        let from = |least| model.range(least..).copied().collect::<Vec<Obj>>();
        assert_eq!(set.functions(), from(FUNCTION));
        assert_eq!(set.builtins(), from(BUILTIN));
        let tables: Vec<Obj> = model.range(..FUNCTION).copied().collect();
        assert_eq!(set.tables(), tables);
        let ty = Ty::of_set(Some(set.clone()));
        assert_eq!(ty, Ty::objs(items));
        assert_eq!(ty.each_function().collect::<Vec<_>>(), from(FUNCTION));
        assert_eq!(ty.each_builtin().collect::<Vec<_>>(), from(BUILTIN));
        assert_eq!(ty.each_of_host().collect::<Vec<_>>(), from(HOST));
    }

    #[test]
    fn sets_are_numbered_from_the_start_for_every_program() {
        let numbers = || {
            Set::forget();
            let [a, b] = [1, 2].map(|item| Set::of(vec![item, FUNCTION + item]));
            let (a, b) = (a.expect("a set"), b.expect("a set"));
            let all = a.union(&b);
            assert_eq!(all.items(), [1, 2, FUNCTION + 1, FUNCTION + 2]);
            [
                a.id(),
                b.id(),
                all.id(),
                all.halves()[0].as_ref().expect("tables").id(),
            ]
        };
        assert_eq!(numbers(), numbers());
    }

    #[test]
    fn a_set_lists_the_members_of_every_kind_in_order_in_either_form() {
        let (mut lists, mut bitmaps) = (0, 0);
        for model in (0..8).flat_map(some_sets) {
            let set = set(&model);
            check(&set, &model);
            for group in [&set.0.tables, &set.0.functions] {
                *(if is_bitmap(group) {
                    &mut bitmaps
                } else {
                    &mut lists
                }) += 1;
            }
        }
        assert!(lists > 100, "{lists} lists");
        assert!(bitmaps > 100, "{bitmaps} bitmaps");
    }

    #[test]
    fn a_union_has_the_members_of_both_and_is_made_once() {
        for seed in 0..4 {
            let models = some_sets(seed);
            for (a, b) in models.iter().zip(&models[1..]) {
                let both: BTreeSet<Obj> = a | b;
                let made = set(a).union(&set(b));
                check(&made, &both);
                assert_eq!(made, set(b).union(&set(a)));
                assert_eq!(made, set(&both), "the way it was made shows");
                assert_eq!(made, made.union(&set(a)));
            }
        }
    }

    #[test]
    fn a_set_contains_its_members_and_nothing_beside_them() {
        for model in (0..4).flat_map(some_sets) {
            let set = set(&model);
            let near = |o: &Obj| {
                [
                    o.saturating_sub(1),
                    *o,
                    o.saturating_add(1),
                    o ^ 64,
                    o ^ BUILTIN,
                ]
            };
            for o in model.iter().flat_map(near) {
                assert_eq!(set.contains(o), model.contains(&o), "{o:#x}");
            }
        }
    }

    #[test]
    fn a_group_is_within_another_when_that_has_all_its_members() {
        for seed in 0..4 {
            let models = some_sets(seed);
            let functions = |model: &BTreeSet<Obj>| -> BTreeSet<Obj> {
                model.range(FUNCTION..).copied().collect()
            };
            for (a, b) in models.iter().zip(&models[1..]) {
                let half: BTreeSet<Obj> = b.iter().copied().step_by(2).collect();
                for (a, b) in [(a, b), (&half, b), (b, &half), (b, b), (a, &(a | b))] {
                    let within = set(a).0.functions.is_within(&set(b).0.functions);
                    assert_eq!(within, functions(a).is_subset(&functions(b)));
                }
            }
        }
    }

    #[test]
    fn halves_and_renamed_tables_leave_the_functions_alone() {
        for model in (0..4).flat_map(some_sets) {
            let whole = set(&model);
            let (tables, functions): (Vec<Obj>, Vec<Obj>) =
                model.iter().partition(|o| **o < FUNCTION);
            assert_eq!(
                whole.halves(),
                [Set::of(tables.clone()), Set::of(functions.clone())]
            );
            assert_eq!(whole.with_tables(|table| table), whole);
            let united = tables.iter().map(|table| table / 100);
            assert_eq!(
                Some(whole.with_tables(|table| table / 100)),
                Set::of(united.chain(functions).collect())
            );
        }
    }

    #[test]
    fn the_first_and_last_objects_of_neighbouring_kinds_are_told_apart() {
        let edges: BTreeSet<Obj> = [0, FUNCTION, BUILTIN, HOST]
            .into_iter()
            .flat_map(|first| [first, first.wrapping_sub(1)])
            .collect();
        check(&set(&edges), &edges);
        // Many on either side of a border: each kind has a span of its own.
        let near = |border: Obj| border - 100..border + 100;
        let dense: BTreeSet<Obj> = [FUNCTION, BUILTIN, HOST]
            .into_iter()
            .flat_map(near)
            .collect();
        check(&set(&dense), &dense);
        check(&set(&dense).union(&set(&edges)), &(&dense | &edges));
    }

    #[test]
    fn a_bitmap_holds_the_highest_objects_there_are() {
        let highest: BTreeSet<Obj> = (u32::MAX - 100..=u32::MAX).collect();
        let whole = set(&highest);
        assert!(is_bitmap(&whole.0.functions));
        check(&whole, &highest);
        let (even, odd): (BTreeSet<Obj>, BTreeSet<Obj>) = highest.iter().partition(|o| *o % 2 == 0);
        assert_eq!(set(&even).union(&set(&odd)), whole);
    }

    #[test]
    fn a_union_of_groups_with_most_members_in_common_is_a_list_when_that_is_smaller() {
        // One or two of each word's objects are in both; only a few are in one of them.
        let every_word = (0..100).map(|word| FUNCTION + word * WORD);
        let common: BTreeSet<Obj> = every_word
            .chain((0..40).map(|word| FUNCTION + word * WORD + 1))
            .collect();
        let with = |bit: u32| -> BTreeSet<Obj> {
            let own = (0..10).map(|word| FUNCTION + word * WORD + bit);
            common.iter().copied().chain(own).collect()
        };
        let (a, b) = (with(2), with(3));
        let both: BTreeSet<Obj> = &a | &b;
        let spans = spans_of(&both.iter().copied().collect::<Vec<_>>());
        assert!(is_smaller(&spans, a.len() + b.len()));
        assert!(!is_smaller(&spans, both.len()));
        let made = set(&a).union(&set(&b));
        assert!(!is_bitmap(&made.0.functions));
        check(&made, &both);
        assert_eq!(made, set(&both));
    }

    #[test]
    fn renaming_the_tables_of_a_bitmap_makes_no_list_of_them() {
        let dense = Set::of((0..4000).collect()).expect("a set");
        let Form::Bitmap(bitmap) = &dense.0.tables.form else {
            panic!("many neighbours take a bitmap");
        };
        assert_eq!(dense.with_tables(|table| table), dense);
        assert_eq!(dense.with_tables(|table| table / 100).len(), 40);
        assert!(bitmap.listed.get().is_none());
    }

    #[test]
    fn many_neighbours_take_a_bitmap_and_those_far_apart_a_list() {
        let dense = Set::of((0..4000).map(|f| FUNCTION + f).collect()).expect("a set");
        assert!(is_bitmap(&dense.0.functions));
        let sparse = Set::of((0..4000).map(|f| FUNCTION + 1000 * f).collect()).expect("a set");
        assert!(!is_bitmap(&sparse.0.functions));
    }

    #[test]
    fn sets_that_differ_in_their_tables_share_their_functions() {
        let functions: Vec<Obj> = (0..4000).map(|f| FUNCTION + f).collect();
        let functions = Set::of(functions).expect("a set");
        let with = |table: Obj| functions.union(&Set::of(vec![table]).expect("a set"));
        assert_ne!(with(1), with(2));
        for set in [with(1), with(2)] {
            let shared = [&set, &functions].map(|set| match &set.0.functions.form {
                Form::Bitmap(bitmap) => Rc::as_ptr(bitmap),
                Form::List(_) => std::ptr::null(),
            });
            assert!(!shared[0].is_null());
            assert_eq!(shared[0], shared[1]);
        }
    }
}
