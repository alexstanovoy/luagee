//! What compiled code takes for true of a program's places, and what becomes of the functions that do when a stranger
//! stores something else.
//!
//! Compiled code stores only what fits, so nothing of the kind is asked of it. Everything else that stores goes
//! through here: loaded code, a host, the library's functions when one of those calls them. The value is stored in any
//! case; if it does not fit, the functions that rely on the place, and those that call them, are not run as compiled
//! any more. That is for good.
//!
//! The facts are data the compiler wrote ([`super::codec`]), read when the first such store needs them.

use super::call::{Args, Entry, Quick};
use super::codec::{Functions, Reader};
use super::error::R;
use super::fuel::FUEL;
use super::gc::Observers;
use super::lib::LOADERS;
use super::value::{FALSE, NIL, TRUE, Value};
use super::{GLOBALS, NATIVE, PLAIN, Tm, Vm};

// What a kind allows: the lowest bits are the compiler's tags for nil, false, true, numbers, strings, tables,
// functions, userdata and threads.
const HAS_NIL: usize = 1;
const HAS_FALSE: usize = 1 << 1;
const HAS_TRUE: usize = 1 << 2;
const HAS_NUMBER: usize = 1 << 3;
const HAS_STRING: usize = 1 << 4;
const HAS_TABLE: usize = 1 << 5;
const HAS_FUNCTION: usize = 1 << 6;
const HAS_USER: usize = 1 << 7;
const HAS_THREAD: usize = 1 << 8;
pub const ANY_TABLE: usize = 1 << 9;
pub const ANY_FUNCTION: usize = 1 << 10;
pub const FRACTIONS: usize = 1 << 11;
pub const NEGATIVE_ZERO: usize = 1 << 12;
pub const NOT_A_NUMBER: usize = 1 << 13;
pub const BOUNDED: usize = 1 << 14;
/// Only some strings, or only those that begin with some.
pub const LISTED: usize = 1 << 15;
pub const BEGINNING: usize = 1 << 16;

// What a place is, with 1 added to twice the number if code relies on its being set by some time.
pub const ITEMS: usize = 1;
pub const OTHERS: usize = 2;
pub const ANY_NAME: usize = 3;
pub const KEYS: usize = 4;
pub const META: usize = 5;
pub const FIELD: usize = 6;
pub const VARIABLE: usize = 7;
/// Not a place, but the slots of a class in the order its fields show.
pub const ORDER: usize = SPECIAL + SPECIALS;
pub const SPECIAL: usize = 8;

/// The integers the compiler counts on to be exact end there.
pub const EXACT: f64 = 2_251_799_813_685_248.0;

/// The places that are no table's and no variable's: raised errors, what coroutines are given and give, the metatables
/// of userdata, those of decoded tables, the table chunks have their globals in when they are loaded, and what makes any
/// table weak or gives any userdata a finalizer.
pub const SPECIALS: usize = 7;
pub const RAISED: usize = 0;
pub const PASSED_IN: usize = 1;
pub const PASSED_OUT: usize = 2;
pub const USER_METAS: usize = 3;
pub const DECODED_METAS: usize = 4;
pub const ENVIRONMENT: usize = 5;
pub const OBSERVERS: usize = 6;

// What is known of a function: whether the program ever gets to it by itself, whether that is only once, ...
pub const REACHED: usize = 1;
pub const ONCE: usize = 2;
pub const VARARG: usize = 4;
pub const ASKS_CALLER: usize = 8;
/// Its compiled code can be called through its value.
pub const ENTERED: usize = 16;
/// The code of a module, which runs when that is first asked for.
pub const MODULE: usize = 32;
/// A coroutine may have to wait in it, and its compiled code cannot.
pub const WAITS: usize = 64;
/// It uses variables of the functions around it.
pub const CAPTURES: usize = 128;
/// The program has the collector call it, whenever that is, and it leads to no code nobody knows.
pub const FINALIZES: usize = 256;

/// How a call of one of the program's functions is run.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Way {
    #[default]
    Compiled,
    Evaluated,
    /// The same with other variables than those there is one of in the program.
    Afresh,
}

/// What the compiler tells the runtime of a program that strangers may change.
#[derive(Debug)]
pub struct Watched {
    /// The facts.
    pub facts: &'static [u8],
    /// Whether some compiled functions go by it that nobody sees the collector at work: they leave things to it that are
    /// still in use, or keep some that are not.
    pub minding: bool,
    /// The numbers of the classes whose tables compiled code may give a mode without knowing the name, in order.
    pub moded: &'static [u32],
    /// The numbers of the library's tables, by their indexes.
    pub library: &'static [u32],
    /// Its functions, for the evaluator.
    pub code: &'static [u8],
    /// The number of the first text places go by.
    pub texts: u32,
    /// How each function is entered through its value.
    pub entries: &'static [(Entry, Quick)],
}

/// What a place may hold.
#[derive(Debug, Default)]
struct Kind {
    allows: usize,
    low: f64,
    high: f64,
    texts: Vec<Value>,
    /// The classes of tables, by number, and the functions: twice their number, plus one for the library's.
    tables: Vec<u32>,
    functions: Vec<u32>,
}

/// A place whose fact some compiled function relies on.
#[derive(Debug, Default)]
struct Place {
    kind: u32,
    /// Some code goes by when it was set.
    ordered: bool,
    broken: bool,
    needed: Functions,
}

/// The places of a class of tables, by the numbers of the facts; 0 is none.
#[derive(Debug, Default)]
struct ClassFacts {
    own: [u32; META + 1],
    /// By the bits of their names.
    fields: Vec<Field>,
    /// The slots in use, in the order their fields show.
    order: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Field {
    name: Value,
    place: u32,
    /// Its slot; past the end of any if it is a hash entry.
    slot: usize,
}

#[derive(Debug, Default)]
struct FunctionFacts {
    flags: usize,
    params: Vec<u32>,
    extra: u32,
    extra_min: usize,
    /// One more than the most there may be; 0 when there is no limit.
    extra_end: usize,
    globals: u32,
    callers: Functions,
    /// Something it relies on, or a function it calls does, is true no more.
    unsound: bool,
    /// The code of a module ran.
    ran: bool,
}

/// The facts of a program, as far as they are still true.
#[derive(Debug, Default)]
pub struct Watch {
    kinds: Vec<Kind>,
    /// By number; place 0 stands for none.
    places: Vec<Place>,
    classes: Vec<ClassFacts>,
    /// By variable: its place, and where it is among the static values, plus one.
    variables: Vec<(u32, u32)>,
    specials: [u32; SPECIALS],
    functions: Vec<FunctionFacts>,
}

impl Watch {
    fn read(facts: &'static [u8], layouts: &'static [&'static [Value]]) -> Watch {
        let mut from = Reader::new(facts);
        let mut watch = Watch {
            places: vec![Place::default()],
            ..Watch::default()
        };
        for _ in 0..from.number() {
            watch.kinds.push(Kind::read(&mut from));
        }
        watch
            .classes
            .resize_with(layouts.len(), ClassFacts::default);
        loop {
            let class = from.number();
            if class == 0 {
                break;
            }
            while let Some((tag, place)) = watch.place(&mut from) {
                if tag == ORDER {
                    let order = (0..from.number()).map(|_| from.number() as u32);
                    watch.classes[class].order = order.collect();
                    continue;
                }
                match (watch.classes.get_mut(class), tag) {
                    (Some(facts), FIELD) => {
                        let name = Value(from.wide());
                        let slot = from.number().wrapping_sub(1);
                        debug_assert!(
                            slot == usize::MAX || layouts[class].get(slot) == Some(&name)
                        );
                        facts.fields.push(Field { name, place, slot });
                    }
                    (Some(facts), _) if tag <= META => facts.own[tag] = place,
                    _ => {}
                }
            }
        }
        for facts in &mut watch.classes {
            facts.fields.sort_unstable();
        }
        loop {
            let var = from.number();
            if var == 0 {
                break;
            }
            let place = watch.place(&mut from).map_or(0, |(_, place)| place);
            if watch.variables.len() < var {
                watch.variables.resize(var, (0, 0));
            }
            watch.variables[var - 1] = (place, from.number() as u32);
        }
        for i in 0..SPECIALS {
            watch.specials[i] = watch.place(&mut from).map_or(0, |(_, place)| place);
        }
        for _ in 0..from.number() {
            watch.functions.push(FunctionFacts::read(&mut from));
        }
        watch
    }

    /// The next place, by what it is and the number it gets; None at the end of a list.
    fn place(&mut self, from: &mut Reader) -> Option<(usize, u32)> {
        let tag = from.number();
        if tag == 0 {
            return None;
        }
        if tag / 2 == ORDER {
            return Some((ORDER, 0));
        }
        self.places.push(Place {
            ordered: tag % 2 == 1,
            kind: from.number() as u32,
            broken: false,
            needed: from.functions(),
        });
        Some((tag / 2, self.places.len() as u32 - 1))
    }

    /// The bytes it takes, counted the same on every system.
    pub(super) fn size(&self) -> usize {
        let kinds = self.kinds.iter();
        let kinds = kinds.map(|k| 12 + 2 * k.texts.len() + k.tables.len() + k.functions.len());
        let classes = self.classes.iter();
        let classes = classes.map(|c| 18 + 6 * c.fields.len() + c.order.len());
        let functions = self.functions.iter();
        let functions = functions.map(|f| 24 + f.params.len());
        let words = kinds.sum::<usize>() + 8 * self.places.len() + classes.sum::<usize>();
        4 * (words + functions.sum::<usize>() + 2 * self.variables.len())
    }

    /// A place's fact is true no more: the functions that rely on it and all that lead to them are unsound. Each is
    /// marked once in the life of a program. True if any was.
    fn break_place(&mut self, place: u32) -> bool {
        let own = &mut self.places[place as usize];
        if std::mem::replace(&mut own.broken, true) {
            return false;
        }
        let mut needed = Vec::new();
        own.needed.read_into(&mut needed);
        self.mark(needed)
    }

    fn mark(&mut self, mut next: Vec<u32>) -> bool {
        let mut any = false;
        while let Some(f) = next.pop() {
            if let Some(facts) = self.functions.get_mut(f as usize)
                && !std::mem::replace(&mut facts.unsound, true)
            {
                any = true;
                facts.callers.read_into(&mut next);
            }
        }
        any
    }
}

/// A place that holds what the compiler did not reckon with.
pub(super) struct Broken {
    pub place: &'static str,
    pub name: Option<Value>,
    /// What it held until now.
    pub was: Vec<Known>,
    pub value: Value,
}

/// What a place may hold, for whoever reads of it.
pub(super) enum Known {
    Kind(&'static str),
    Exactly(Value),
    /// The program's function with this number.
    Function(u32),
    Library(&'static str, &'static str),
}

impl Watch {
    /// How many functions run in the evaluator.
    fn unsound(&self) -> usize {
        let functions = self.functions.iter();
        functions
            .filter(|facts| facts.unsound && facts.flags & REACHED != 0)
            .count()
    }

    fn describe(&self, place: u32, value: Value, globals: u32) -> Broken {
        let (what, name) = self.name(place, globals);
        Broken {
            place: what,
            name,
            was: self.kinds[self.places[place as usize].kind as usize].describe(),
            value,
        }
    }

    fn name(&self, place: u32, globals: u32) -> (&'static str, Option<Value>) {
        for (class, facts) in self.classes.iter().enumerate() {
            let is_global = class as u32 == globals;
            if let Some(field) = facts.fields.iter().find(|field| field.place == place) {
                return (if is_global { "global" } else { "field" }, Some(field.name));
            }
            if let Some(own) = facts.own.iter().position(|own| *own == place) {
                let what = match (own, is_global) {
                    (ITEMS, _) => "an item of a table",
                    (META, true) => "the metatable of the globals",
                    (META, false) => "the metatable of a table",
                    (KEYS, _) => "a key of a table",
                    (ANY_NAME, true) => "a global with a computed name",
                    _ => "a field with a computed name",
                };
                return (what, None);
            }
        }
        let special = self.specials.iter().position(|own| *own == place);
        let what = match special {
            Some(RAISED) => "an error",
            Some(PASSED_IN) => "a value given to a coroutine",
            Some(PASSED_OUT) => "a value a coroutine gave",
            Some(ENVIRONMENT) => "the globals of loaded code",
            Some(USER_METAS) => "the metatable of a userdata",
            Some(OBSERVERS) => "`__mode` or `__gc` in a table",
            Some(_) => "the metatable of a decoded table",
            None => "a variable that functions share",
        };
        (what, None)
    }
}

impl Kind {
    fn describe(&self) -> Vec<Known> {
        let has = |tag: usize| self.allows & tag != 0;
        let mut known = Vec::new();
        if has(HAS_NIL) {
            known.push(Known::Kind("nil"));
        }
        if has(HAS_FALSE | HAS_TRUE) {
            known.push(Known::Kind("boolean"));
        }
        if has(HAS_NUMBER) {
            known.push(match self.low == self.high {
                true => Known::Exactly(Value::canonical_num(self.low)),
                false if has(FRACTIONS) => Known::Kind("number"),
                false => Known::Kind("whole number"),
            });
        }
        if has(HAS_STRING) {
            match (&self.texts[..], has(LISTED)) {
                ([text], true) => known.push(Known::Exactly(*text)),
                _ => known.push(Known::Kind("string")),
            }
        }
        if has(HAS_TABLE) {
            known.push(Known::Kind("table"));
        }
        if has(HAS_FUNCTION) {
            let library = |index: u32| super::lib::describe(Value::func(index));
            known.push(match self.functions[..] {
                [one] if one % 2 == 0 => Known::Function(one / 2),
                [one] => library(one / 2).map_or(Known::Kind("function"), |(library, name)| {
                    Known::Library(library, name)
                }),
                _ => Known::Kind("function"),
            });
        }
        for (tag, name) in [(HAS_USER, "userdata"), (HAS_THREAD, "thread")] {
            if has(tag) {
                known.push(Known::Kind(name));
            }
        }
        known
    }

    fn read(from: &mut Reader) -> Kind {
        let allows = from.number();
        let mut kind = Kind {
            allows,
            low: f64::NEG_INFINITY,
            high: f64::INFINITY,
            ..Kind::default()
        };
        if allows & BOUNDED != 0 {
            (kind.low, kind.high) = (from.float(), from.float());
        }
        if allows & (LISTED | BEGINNING) != 0 {
            kind.texts = (0..from.number()).map(|_| Value(from.wide())).collect();
        }
        if allows & ANY_TABLE == 0 {
            kind.tables = from.list();
        }
        if allows & ANY_FUNCTION == 0 {
            kind.functions = from.list();
        }
        kind
    }

    fn allows_number(&self, n: f64) -> bool {
        if n.is_nan() {
            return self.allows & NOT_A_NUMBER != 0;
        }
        let whole = n.trunc() == n;
        let negative_zero = n == 0.0 && n.is_sign_negative();
        n >= self.low
            && n <= self.high
            && (whole || self.allows & FRACTIONS != 0)
            && (!negative_zero || self.allows & NEGATIVE_ZERO != 0)
    }
}

impl FunctionFacts {
    fn read(from: &mut Reader) -> FunctionFacts {
        let flags = from.number();
        let mut facts = FunctionFacts {
            flags,
            ..FunctionFacts::default()
        };
        if flags & REACHED == 0 {
            return facts;
        }
        loop {
            let kind = from.number();
            if kind == 0 {
                break;
            }
            facts.params.push(kind as u32 - 1);
        }
        if flags & VARARG != 0 {
            facts.extra = from.number() as u32;
            (facts.extra_min, facts.extra_end) = (from.number(), from.number());
        }
        facts.globals = from.number() as u32;
        facts.callers = from.functions();
        facts
    }
}

/// Whether a metatable with such a field makes tables weak or gives userdata a finalizer.
fn observes(key: Value) -> bool {
    key == Tm::Mode.name() || key == Tm::Gc.name()
}

/// Whether a number is one the compiler takes the keys of items to be.
fn is_plain_index(n: f64) -> bool {
    n.trunc() == n && n.abs() <= EXACT
}

/// The number of a table's class; 0 is one nobody knows.
fn class_of(layout: u32) -> u32 {
    layout & !PLAIN
}

impl Vm {
    /// Whether anything is asked of what strangers store.
    #[inline(always)]
    pub fn is_watching(&self) -> bool {
        self.x.program.loading.is_some()
    }

    #[inline(always)]
    pub(super) fn watched(&self) -> Option<&'static Watched> {
        self.x.program.loading.map(|loading| loading.watched)
    }

    /// The facts, for as long as `work` takes. They are read when first asked for, and count as memory from then on.
    fn watching<T: Default>(&mut self, work: impl FnOnce(&mut Vm, &mut Watch) -> T) -> R<T> {
        let Some(watched) = self.watched() else {
            return Ok(T::default());
        };
        let mut watch = match self.x.watch.take() {
            Some(watch) => watch,
            None => {
                // They take less than four words for each character.
                self.admit(watched.facts.len().saturating_mul(32))?;
                let watch = Watch::read(watched.facts, self.x.program.layouts);
                self.count_aside(watch.size() as isize);
                Box::new(watch)
            }
        };
        let done = work(self, &mut watch);
        self.x.watch = Some(watch);
        Ok(done)
    }

    // --- does it fit ----------------------------------------------------------------------------------------

    fn fits(&self, watch: &Watch, kind: u32, value: Value) -> bool {
        let Some(kind) = watch.kinds.get(kind as usize) else {
            return false;
        };
        let has = |tag: usize| kind.allows & tag != 0;
        if value.is_num() {
            return has(HAS_NUMBER) && kind.allows_number(value.f());
        }
        if value.is_table() {
            let class = class_of(self.tables[value.at()].layout);
            return has(HAS_TABLE) && (has(ANY_TABLE) || kind.tables.binary_search(&class).is_ok());
        }
        if value.is_func() {
            return has(HAS_FUNCTION)
                && (has(ANY_FUNCTION) || self.fits_function(watch, kind, value));
        }
        if value.is_str() {
            return has(HAS_STRING) && self.fits_text(kind, value);
        }
        match value {
            NIL => has(HAS_NIL),
            FALSE => has(HAS_FALSE),
            TRUE => has(HAS_TRUE),
            _ if value.is_user() => has(HAS_USER),
            _ => has(HAS_THREAD),
        }
    }

    fn fits_text(&self, kind: &Kind, value: Value) -> bool {
        let mut texts = kind.texts.iter();
        if kind.allows & LISTED != 0 {
            return texts.any(|text| self.priced(|| self.raw_eq(*text, value)));
        }
        let begins = |text: &Value| {
            let (mut own, mut other) = ([0; 8], [0; 8]);
            let text = self.bytes(*text, &mut own);
            self.bytes(value, &mut other).starts_with(text)
        };
        kind.allows & BEGINNING == 0 || texts.any(begins)
    }

    fn fits_function(&self, watch: &Watch, kind: &Kind, value: Value) -> bool {
        let func = &self.funcs[value.at()];
        let number = match func.proto.checked_sub(NATIVE) {
            // Each wrapped coroutine and each `gmatch` is a function of its own: of those the program itself makes, the
            // compiler knows what they give.
            Some(_) if func.fresh => return false,
            Some(index) => index * 2 + 1,
            None => func.proto * 2,
        };
        kind.functions.binary_search(&number).is_ok()
            && (number % 2 == 1 || self.is_ordinary(watch, value))
    }

    /// Whether a function of the program is one that its compiled code stands for: it captured the variables that code
    /// uses, and its globals are where that code looks for them.
    fn is_ordinary(&self, watch: &Watch, f: Value) -> bool {
        let func = &self.funcs[f.at()];
        let Some(facts) = watch.functions.get(func.proto as usize) else {
            return false;
        };
        let reached = facts.flags & REACHED != 0;
        !func.fresh && (!reached || self.fits(watch, facts.globals, Value::table(func.env)))
    }

    // --- what strangers store -------------------------------------------------------------------------------

    /// Somebody is about to store `t[key] = value`, past all metamethods. The key is neither nil nor NaN, and the one
    /// there is of its text.
    #[inline]
    pub fn stray(&mut self, t: Value, key: Value, value: Value) -> R<()> {
        let matters = self.tables[t.at()].layout != 0 || observes(key);
        if matters && !self.is_vouched() && self.is_watching() {
            return self.stray_far(t, key, value);
        }
        Ok(())
    }

    /// `rawset` by anybody.
    #[inline]
    pub fn set_any(&mut self, t: Value, key: Value, value: Value) -> R<()> {
        self.check_key(key)?;
        self.put_any(t, key, value)
    }

    /// The same with a key that is neither nil nor NaN.
    #[inline]
    pub fn put_any(&mut self, t: Value, mut key: Value, value: Value) -> R<()> {
        if key.is_long() {
            // The names of fields are known by the one there is of each text.
            key = self.canonical(key)?;
        }
        self.stray(t, key, value)?;
        self.put(t, key, value)
    }

    /// `setmetatable` by anybody.
    pub fn set_any_meta(&mut self, t: Value, meta: Value) -> R<()> {
        self.stray_meta(t, meta)?;
        self.set_meta(t, meta);
        Ok(())
    }

    #[inline(never)]
    fn stray_far(&mut self, t: Value, key: Value, value: Value) -> R<()> {
        let class = class_of(self.tables[t.at()].layout) as usize;
        self.watching(|vm, watch| {
            if observes(key) && value != NIL {
                vm.expect_observers(watch, value);
            }
            let facts = &watch.classes[class];
            let (items, others) = (facts.own[ITEMS], facts.own[OTHERS]);
            let (all, keys) = (facts.own[ANY_NAME], facts.own[KEYS]);
            if key.is_num() {
                vm.hold_against(watch, items, value);
                if value != NIL && !is_plain_index(key.f()) {
                    vm.hold_against(watch, keys, key);
                }
                return;
            }
            let field = facts.fields.binary_search_by_key(&key, |field| field.name);
            let field = field.map_or(0, |at| facts.fields[at].place);
            vm.hold_against(watch, if key.is_str() { field } else { others }, value);
            vm.hold_against(watch, all, value);
            if value != NIL {
                // Where the keys are listed, one nobody knew would be missing.
                vm.hold_against(watch, keys, key);
            }
        })
    }

    fn hold_against(&mut self, watch: &mut Watch, place: u32, value: Value) {
        let own = &watch.places[place as usize];
        if place != 0 && !own.broken && !self.fits(watch, own.kind, value) {
            self.give_up(watch, place, value);
        }
    }

    /// From here on a place may hold anything: first of all this.
    fn give_up(&mut self, watch: &mut Watch, place: u32, value: Value) {
        let relied_on = !watch.places[place as usize].needed.is_empty();
        if watch.break_place(place) {
            self.note_break(watch);
        }
        if relied_on && self.x.explaining.is_on() {
            let globals = class_of(self.tables[GLOBALS.at()].layout);
            self.explain(&watch.describe(place, value, globals), watch.unsound());
        }
    }

    /// Some function is unsound from here on.
    fn note_break(&mut self, watch: &mut Watch) {
        (self.x.wary, self.x.broken) = (true, true);
        self.lose_order(watch);
    }

    /// The order in which the program does things is not certain any more: what is unsound does others, and so does a
    /// function that is called as the program itself never calls it. The first time, what code expects to be set by now,
    /// and is not, may never be.
    fn lose_order(&mut self, watch: &mut Watch) {
        if std::mem::replace(&mut self.x.unordered, true) {
            return;
        }
        let unset: Vec<u32> = (1..watch.places.len() as u32)
            .filter(|place| watch.places[*place as usize].ordered)
            .collect();
        if unset.is_empty() {
            return;
        }
        let mut set = vec![false; watch.places.len()];
        for t in 0..self.tables.len() {
            let class = class_of(self.tables[t].layout) as usize;
            if class == 0 || self.tables[t].mark == super::gc::FREE {
                continue;
            }
            let facts = &watch.classes[class];
            set[facts.own[META] as usize] |= self.tables[t].meta != 0;
            for field in &facts.fields {
                let place = field.place as usize;
                if watch.places[place].ordered && !set[place] {
                    set[place] = self.field_at(t, field) != NIL;
                }
            }
        }
        for (place, at) in &watch.variables {
            let value = (*at as usize).checked_sub(1).map(|at| self.s[at]);
            set[*place as usize] |= value.is_some_and(|value| value != NIL);
        }
        for place in unset {
            if !set[place as usize] && watch.break_place(place) {
                (self.x.wary, self.x.broken) = (true, true);
            }
        }
    }

    /// Somebody is about to give a table another metatable, or none.
    pub fn stray_meta(&mut self, t: Value, meta: Value) -> R<()> {
        if self.is_vouched() || !self.is_watching() {
            return Ok(());
        }
        let class = class_of(self.tables[t.at()].layout) as usize;
        let (mode, moded) = match meta {
            NIL => (NIL, false),
            _ => (
                self.metamethod_of(meta.at() as u32, Tm::Mode),
                self.may_be_moded(meta),
            ),
        };
        if class == 0 && mode == NIL && !moded {
            return Ok(());
        }
        self.watching(|vm, watch| {
            if mode != NIL {
                vm.expect_observers(watch, mode);
            } else if moded {
                vm.expect_moded(watch, meta);
            }
            let place = watch.classes[class].own[META];
            vm.hold_against(watch, place, meta);
        })
    }

    /// Whether compiled code may give a table a mode, or did, without knowing the name.
    fn may_be_moded(&self, t: Value) -> bool {
        let class = class_of(self.tables[t.at()].layout);
        let watched = self.watched();
        watched.is_some_and(|watched| watched.moded.binary_search(&class).is_ok())
    }

    /// There are weak tables or finalizers from here on. No compiled function runs any more that leaves things to the
    /// collector too early or too late: those under way all wait for code that may be anybody's, and are left after that.
    fn expect_observers(&mut self, watch: &mut Watch, value: Value) {
        self.x.observers = Observers::Expected;
        self.hold_against(watch, watch.specials[OBSERVERS], value);
    }

    /// There may be any time: a table has a metatable that may get a mode while compiled code runs, which could not be
    /// left there.
    fn expect_moded(&mut self, watch: &mut Watch, meta: Value) {
        self.x.observers = Observers::Expected;
        if !watch.break_place(watch.specials[OBSERVERS]) {
            return;
        }
        self.note_break(watch);
        if self.x.explaining.is_on() {
            let what = Broken {
                place: "the metatable of a table",
                name: None,
                was: vec![Known::Kind("table whose names are all known")],
                value: meta,
            };
            self.explain(&what, watch.unsound());
        }
    }

    /// The same once the collector came by one that nobody told of.
    pub(super) fn notice_observers(&mut self) -> R<()> {
        self.watching(|vm, watch| vm.expect_observers(watch, TRUE))
    }

    /// The collector took values out of a weak table. Where the program itself makes none weak, its fields have one for
    /// good: from here on they do not. Compiled code that goes by that is not under way: it goes by the metatable too,
    /// and left when that made the table weak.
    pub(super) fn lose_fields(&mut self, t: usize) {
        let Some(mut watch) = self.x.watch.take() else {
            return;
        };
        let class = class_of(self.tables[t].layout) as usize;
        for i in 0..watch.classes[class].fields.len() {
            let field = watch.classes[class].fields[i];
            let own = &watch.places[field.place as usize];
            let lost = !own.broken && self.field_at(t, &field) == NIL;
            if lost && !self.fits(&watch, own.kind, NIL) && watch.break_place(field.place) {
                self.note_break(&mut watch);
            }
        }
        self.x.watch = Some(watch);
    }

    /// Somebody is about to clear a table: every key loses its value.
    pub fn stray_clear(&mut self, t: Value) -> R<()> {
        let class = class_of(self.tables[t.at()].layout) as usize;
        if class == 0 || self.is_vouched() || !self.is_watching() {
            return Ok(());
        }
        self.watching(|vm, watch| {
            for i in 0..watch.classes[class].fields.len() {
                let place = watch.classes[class].fields[i].place;
                vm.hold_against(watch, place, NIL);
            }
        })
    }

    /// Code of the program that the evaluator runs is about to set a captured variable.
    pub fn stray_variable(&mut self, var: usize, value: Value) -> R<()> {
        self.watching(|vm, watch| {
            let place = watch.variables.get(var).map_or(0, |own| own.0);
            vm.hold_against(watch, place, value);
        })
    }

    /// Whether a value is one the compiler knows, to the sign of a zero.
    pub(super) fn is_same(&self, value: Value, known: Value) -> bool {
        value == known || value.is_str() && known.is_str() && self.raw_eq(value, known)
    }

    /// A value is about to come to one of the places that are no table's.
    pub fn stray_special(&mut self, special: usize, value: Value) -> R<()> {
        self.watching(|vm, watch| vm.hold_against(watch, watch.specials[special], value))
    }

    /// The same for all values of a list on the stack.
    pub(super) fn stray_list(&mut self, special: usize, a: Args) -> R<()> {
        if a.n == 0 || self.is_vouched() {
            return Ok(());
        }
        self.watching(|vm, watch| {
            let place = watch.specials[special];
            (a.base..a.base + a.n).for_each(|at| vm.hold_against(watch, place, vm.stack[at]));
        })
    }

    /// Somebody is about to give a function other globals.
    pub fn stray_globals(&mut self, f: Value, env: Value) -> R<()> {
        let proto = self.funcs[f.at()].proto;
        if proto >= super::dynamic::LOADED || self.is_vouched() {
            return Ok(());
        }
        self.watching(|vm, watch| {
            let Some(facts) = watch.functions.get(proto as usize) else {
                return;
            };
            let reached = facts.flags & REACHED != 0;
            if reached && !vm.fits(watch, facts.globals, env) && watch.mark(vec![proto]) {
                vm.note_break(watch);
                if vm.x.explaining.is_on() {
                    let what = Broken {
                        place: "the globals of a function",
                        name: None,
                        was: vec![Known::Kind("table the program knows")],
                        value: env,
                    };
                    vm.explain(&what, watch.unsound());
                }
            }
        })
    }

    // --- how it is run --------------------------------------------------------------------------------------

    /// How a call runs that no compiled code vouches for: as compiled if the function relies on nothing that is true no
    /// more, and is given what the compiler reckoned with. `waits`: a coroutine may be suspended in it.
    pub(super) fn way(&mut self, f: Value, a: Args, waits: bool) -> R<Way> {
        let proto = self.funcs[f.at()].proto;
        if proto >= super::dynamic::LOADED {
            return Ok(Way::Compiled);
        }
        // The library may be called before what it calls.
        let vouched = self.x.vouched == proto + 1;
        if vouched {
            self.x.vouched = 0;
        }
        self.watching(|vm, watch| vm.way_of(watch, f, a, (vouched, waits)))
    }

    /// `vouched`: it is the one call there is of a function that runs once.
    fn way_of(
        &mut self,
        watch: &mut Watch,
        f: Value,
        a: Args,
        (vouched, waits): (bool, bool),
    ) -> Way {
        let func = &self.funcs[f.at()];
        let (fresh, proto) = (func.fresh, func.proto as usize);
        let Some(facts) = watch.functions.get_mut(proto) else {
            return Way::Evaluated;
        };
        let once = facts.flags & ONCE != 0;
        let first = once && (vouched || facts.flags & MODULE != 0 && !facts.ran);
        if fresh || once && !first {
            self.lose_order(watch);
            return Way::Afresh;
        }
        facts.ran |= first;
        let may_wait = facts.flags & WAITS != 0;
        if !self.runs(watch, &watch.functions[proto], f, a) {
            self.lose_order(watch);
            return Way::Evaluated;
        }
        match waits && may_wait {
            true => Way::Evaluated,
            false => Way::Compiled,
        }
    }

    fn runs(&self, watch: &Watch, facts: &FunctionFacts, f: Value, a: Args) -> bool {
        let compiled = facts.flags & (REACHED | ENTERED | ASKS_CALLER) == REACHED | ENTERED;
        if !compiled || facts.unsound || !self.is_ordinary(watch, f) {
            return false;
        }
        let count = facts.params.len();
        let mut params = facts.params.iter().enumerate();
        if !params.all(|(i, kind)| self.fits(watch, *kind, self.arg(a, i))) {
            return false;
        }
        let extra = a.n.saturating_sub(count);
        let known = extra >= facts.extra_min
            && (facts.extra_end == 0 || extra < facts.extra_end)
            && (count..count + extra).all(|i| self.fits(watch, facts.extra, self.arg(a, i)));
        facts.flags & VARARG == 0 || known
    }

    /// Whether a finalizer may run in the middle of compiled code: that reckons with those the program has by itself, as
    /// long as they do what it knows.
    pub(super) fn is_expected(&mut self, finalizer: Value, user: Value) -> R<bool> {
        if !finalizer.is_func() || self.funcs[finalizer.at()].proto >= super::dynamic::LOADED {
            return Ok(false);
        }
        // They stay above the top of the stack: nothing else is put there meanwhile.
        let a = self.args(&[user])?;
        self.watching(|vm, watch| {
            let facts = watch.functions.get(vm.funcs[finalizer.at()].proto as usize);
            facts.is_some_and(|facts| {
                facts.flags & (FINALIZES | ONCE) == FINALIZES && vm.runs(watch, facts, finalizer, a)
            })
        })
    }

    /// The next call of a function that runs once is the one its compiled code is for.
    pub(crate) fn vouch_for(&mut self, f: Value) {
        self.x.vouched = self.funcs[f.at()].proto + 1;
    }

    /// Whether one of the program's functions uses variables of those around it, as far as the runtime is told.
    pub(crate) fn captures(&mut self, proto: u32) -> R<bool> {
        self.watching(|_, watch| {
            let facts = watch.functions.get(proto as usize);
            facts.is_some_and(|facts| facts.flags & CAPTURES != 0)
        })
    }

    /// Whether a compiled function must be left: strangers may just have run.
    #[inline(always)]
    pub fn leaves(&mut self, f: u32) -> bool {
        self.x.wary && self.must_leave(f)
    }

    #[cold]
    #[inline(never)]
    fn must_leave(&mut self, f: u32) -> bool {
        if self.x.leave_every != 0 {
            self.x.until_left = self.x.until_left.saturating_sub(1);
            if self.x.until_left == 0 {
                self.x.until_left = self.x.leave_every;
                return true;
            }
        }
        self.is_unsound(f)
    }

    /// From here on every so many places where a function might have to be left, it is, as if something had changed. 0:
    /// none.
    pub(super) fn leave_every(&mut self, count: u32) {
        (self.x.leave_every, self.x.until_left) = (count, count);
        self.x.wary = count != 0;
        // Nobody vouches for calls after a change, and some cost more then: not where that is compared.
        self.x.broken = count != 0 && !FUEL;
    }

    /// Whether tests leave functions to compare what the two ways to run them spend. The evaluator does some things more
    /// often than compiled code, and keeps values for longer or shorter; neither may show there.
    #[inline(always)]
    pub(super) fn is_compared(&self) -> bool {
        FUEL && self.x.leave_every != 0
    }

    /// Does what one of the two does less often or never: that is paid for, but not where they are compared.
    pub(super) fn priced<T>(&self, work: impl FnOnce() -> T) -> T {
        let before = self.fuel.left();
        let done = work();
        if self.is_compared() {
            self.fuel.fill(before);
        }
        done
    }

    pub(super) fn is_unsound(&self, f: u32) -> bool {
        let watch = self.x.watch.as_ref();
        watch.is_some_and(|watch| watch.functions[f as usize].unsound)
    }

    // --- fields in slots ------------------------------------------------------------------------------------

    /// What a table has in a slot.
    fn in_slot(&self, t: Value, slot: usize) -> Value {
        match t {
            GLOBALS => self.s[self.x.program.first_global + slot],
            _ => self.tables[t.at()].slot(slot),
        }
    }

    /// How many fields a table has in slots.
    pub(super) fn count_slotted(&self, t: Value) -> usize {
        let table = &self.tables[t.at()];
        let slots = match table.has_slots() {
            true => self.x.program.layouts[table.layout as usize].len(),
            false => 0,
        };
        let used = (0..slots).filter(|slot| self.in_slot(t, *slot) != NIL);
        used.count()
    }

    /// The fields a table has in slots, in the order they first show in the program: that is where the interpreter has
    /// them, as far as a compiler can tell.
    pub(super) fn slotted(&mut self, t: Value) -> R<Vec<(Value, Value)>> {
        let layout = self.tables[t.at()].layout as usize;
        if !self.tables[t.at()].has_slots() {
            return Ok(Vec::new());
        }
        self.watching(|vm, watch| {
            let names = vm.x.program.layouts[layout];
            let fields = watch.classes[layout].order.iter().map(|slot| {
                let slot = *slot as usize;
                (names[slot], vm.in_slot(t, slot))
            });
            fields.collect()
        })
    }

    /// The key and value after `key` in a table that has fields in slots: they come after its items.
    #[cold]
    pub(super) fn next_slotted(&mut self, t: Value, key: Value) -> R<Option<(Value, Value)>> {
        let fields = self.slotted(t)?;
        let table = &self.tables[t.at()];
        let items = table.arr.len();
        let field = fields.iter().position(|(name, _)| *name == key);
        let from = match (field, table.position(key, self.seed)) {
            (Some(at), _) => items + at + 1,
            (None, Some(at)) if at > items => at + fields.len(),
            (None, Some(at)) => at,
            (None, None) => return Err(self.error("invalid key to 'next'")),
        };
        self.spend(1_u64);
        if from < items
            && let Some((key, value, _)) = table.at(from).filter(|found| found.2 <= items)
        {
            return Ok(Some((key, value)));
        }
        let left = fields.iter().skip(from.saturating_sub(items));
        if let Some(field) = left.into_iter().find(|(_, value)| *value != NIL) {
            return Ok(Some(*field));
        }
        let next = table.at(from.saturating_sub(fields.len()).max(items));
        Ok(next.map(|(key, value, _)| (key, value)))
    }

    /// Clears a table, its fields in slots as well.
    pub(super) fn clear_all(&mut self, t: Value) -> R<()> {
        self.stray_clear(t)?;
        self.tm(t).clear();
        if t == GLOBALS && self.tables[t.at()].has_slots() {
            let slots = self.x.program.layouts[self.tables[t.at()].layout as usize].len();
            let first = self.x.program.first_global;
            self.s[first..first + slots].fill(NIL);
        }
        Ok(())
    }

    // --- for tests ------------------------------------------------------------------------------------------

    /// Every place whose fact is still said to be true holds what fits it: looked at whenever a test collects at every
    /// chance.
    pub(super) fn check_facts(&mut self) -> R<()> {
        self.watching(|vm, watch| {
            for t in 1..vm.tables.len() {
                vm.check_table_facts(watch, t);
            }
            for (var, (place, at)) in watch.variables.iter().enumerate() {
                if let Some(at) = (*at as usize).checked_sub(1) {
                    let value = vm.s[at];
                    // It is nil before its declaration, where no code can name it.
                    let holds = value == NIL || vm.holds(watch, *place, value);
                    assert!(holds, "variable {var} holds {value:?}, which does not fit");
                }
            }
        })
    }

    /// Whether a place holds what fits its fact, if that is still said to be true, or is not set yet.
    fn holds(&self, watch: &Watch, place: u32, value: Value) -> bool {
        let own = &watch.places[place as usize];
        let unset = own.ordered && value == NIL;
        place == 0
            || own.broken
            || unset
            || self.fits(watch, own.kind, value)
            || self.is_given_up(watch, own.kind, value)
    }

    /// Whether a value is one of a place's functions, but with other globals than its compiled code is for: then that and
    /// all that call it are unsound, whatever place they find it in.
    fn is_given_up(&self, watch: &Watch, kind: u32, value: Value) -> bool {
        let Some(func) = self.funcs.get(value.at()).filter(|_| value.is_func()) else {
            return false;
        };
        let listed = &watch.kinds[kind as usize].functions;
        let facts = watch.functions.get(func.proto as usize);
        !func.fresh
            && facts.is_some_and(|facts| facts.unsound)
            && listed.binary_search(&(func.proto * 2)).is_ok()
    }

    /// What a table holds in a field of its class.
    fn field_at(&self, t: usize, field: &Field) -> Value {
        let table = &self.tables[t];
        match table.has_slots() && field.slot != usize::MAX {
            true if t == GLOBALS.at() => self.s[self.x.program.first_global + field.slot],
            true => table.slot(field.slot),
            false => table.entry_of(field.name, self.seed).0,
        }
    }

    fn check_table_facts(&self, watch: &Watch, t: usize) {
        let table = &self.tables[t];
        let class = class_of(table.layout) as usize;
        if class == 0 || table.mark == super::gc::FREE {
            return;
        }
        let facts = &watch.classes[class];
        let holds = |place: u32, value: Value| self.holds(watch, place, value);
        // The library's own searchers are there from the start.
        let own = Value::table(t as u32) == LOADERS;
        let items = facts.own[ITEMS];
        if items != 0 && !own && !watch.places[items as usize].broken {
            for item in &table.arr {
                assert!(holds(items, *item), "table {t} has the item {item:?}");
            }
        }
        for field in &facts.fields {
            let (name, value) = (field.name, self.field_at(t, field));
            assert!(
                holds(field.place, value),
                "table {t} has {value:?} in {name:?}"
            );
        }
        let meta = match table.meta {
            0 => NIL,
            meta => Value::table(meta),
        };
        // One is set after the table is made, before any other code sees it.
        assert!(
            meta == NIL || holds(facts.own[META], meta),
            "table {t} has the metatable {meta:?}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::codec::Writer;
    use super::*;

    #[test]
    fn a_kind_tells_whole_numbers_and_signs_apart() {
        let kind = Kind {
            allows: HAS_NUMBER | BOUNDED,
            low: 0.0,
            high: 10.0,
            ..Kind::default()
        };
        let fits = [0.0, 10.0, 3.0].map(|n| kind.allows_number(n));
        assert_eq!(fits, [true; 3]);
        let not = [-0.0, 0.5, 11.0, -1.0, f64::NAN, f64::INFINITY];
        assert_eq!(not.map(|n| kind.allows_number(n)), [false; 6]);
    }

    #[test]
    fn a_broken_place_marks_whoever_leads_to_a_function_that_relied_on_it() {
        let written = |numbers: &[usize]| {
            let mut out = Writer::default();
            out.functions(numbers);
            Reader::new(out.done().leak()).functions()
        };
        let function = |callers: &[usize]| FunctionFacts {
            flags: REACHED,
            callers: written(callers),
            ..FunctionFacts::default()
        };
        let mut watch = Watch {
            places: vec![
                Place::default(),
                Place {
                    needed: written(&[2]),
                    ..Place::default()
                },
            ],
            // 0 calls 1, which calls 2 and itself; 3 has nothing to do with them.
            functions: vec![
                function(&[]),
                function(&[0, 1]),
                function(&[1]),
                function(&[]),
            ],
            ..Watch::default()
        };
        assert!(watch.break_place(1));
        let unsound: Vec<bool> = watch.functions.iter().map(|f| f.unsound).collect();
        assert_eq!(unsound, [true, true, true, false]);
        assert!(!watch.break_place(1), "it is broken for good");
    }
}
