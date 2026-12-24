//! What compiled code takes for true of a program's places, and what becomes of the functions that do when a stranger
//! stores something else.
//!
//! Compiled code stores only what fits, so nothing of the kind is asked of it. Everything else that stores goes
//! through here: loaded code, a host, the library's functions when one of those calls them. The value is stored in any
//! case; if it does not fit, the functions that rely on the place, and those that call them, are not run as compiled
//! any more. That is for good.
//!
//! The facts are data the compiler wrote, read when the first such store needs them. Their numbers are printable
//! characters, five bits in each and one that says that more follow, so that they take little room in the source of a
//! program.

use super::error::R;
use super::lib::LOADERS;
use super::value::{FALSE, NIL, TRUE, Value};
use super::{GLOBALS, NATIVE, PLAIN, Vm, num};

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
pub const SPECIAL: usize = 8;

/// The places that are no table's and no variable's: raised errors, what coroutines are given and give, the metatables
/// of userdata, and those of decoded tables.
pub const SPECIALS: usize = 5;
pub const RAISED: usize = 0;
pub const PASSED_IN: usize = 1;
pub const PASSED_OUT: usize = 2;
pub const USER_METAS: usize = 3;
pub const DECODED_METAS: usize = 4;

// What is known of a function.
pub const COMPILED: usize = 1;
pub const ONCE: usize = 2;
pub const VARARG: usize = 4;
pub const ASKS_CALLER: usize = 8;

/// What the compiler tells the runtime of a program that strangers may change.
#[derive(Debug)]
pub struct Watched {
    /// The facts.
    pub facts: &'static [u8],
    /// The numbers of the library's tables, by their indexes.
    pub library: &'static [u32],
}

/// Writes numbers as printable characters: neither a quote nor a backslash is among them.
#[derive(Default)]
pub struct Writer(Vec<u8>);

/// The characters: from `0` on, without the backslash.
const FIRST: u8 = b'0';
const LEFT_OUT: u8 = b'\\';
const BITS: u32 = 5;
const MORE: u64 = 1 << BITS;

impl Writer {
    pub fn wide(&mut self, mut n: u64) {
        loop {
            let digit = n % MORE;
            n >>= BITS;
            let more = if n > 0 { MORE } else { 0 };
            let c = FIRST + (digit | more) as u8;
            self.0.push(if c < LEFT_OUT { c } else { c + 1 });
            if n == 0 {
                return;
            }
        }
    }

    pub fn number(&mut self, n: usize) {
        self.wide(n as u64);
    }

    /// A whole number of moderate size is short; anything else is all of its bits.
    pub fn float(&mut self, n: f64) {
        let whole = n as i64;
        if whole as f64 == n && whole.unsigned_abs() < 1 << 60 {
            self.wide(whole.unsigned_abs() << 2 | u64::from(whole < 0) << 1);
        } else {
            self.number(1);
            self.wide(n.to_bits());
        }
    }

    /// Numbers in ascending order.
    pub fn list(&mut self, numbers: &[usize]) {
        self.number(numbers.len());
        let mut before = 0;
        for n in numbers {
            self.number(n - before);
            before = *n;
        }
    }

    pub fn raw(&mut self, written: &[u8]) {
        self.0.extend_from_slice(written);
    }

    pub fn done(self) -> Vec<u8> {
        self.0
    }
}

/// Reads what a [`Writer`] wrote. The compiler wrote it for this very runtime: past its end there are only zeros.
pub struct Reader(std::slice::Iter<'static, u8>);

impl Reader {
    pub fn new(bytes: &'static [u8]) -> Reader {
        Reader(bytes.iter())
    }

    pub fn wide(&mut self) -> u64 {
        let (mut n, mut shift) = (0, 0);
        for &c in self.0.by_ref() {
            let digit = u64::from(if c > LEFT_OUT { c - 1 } else { c } - FIRST);
            n |= (digit % MORE).checked_shl(shift).unwrap_or(0);
            shift += BITS;
            if digit < MORE {
                break;
            }
        }
        n
    }

    pub fn number(&mut self) -> usize {
        self.wide() as usize
    }

    pub fn float(&mut self) -> f64 {
        match self.wide() {
            1 => f64::from_bits(self.wide()),
            n if n & 2 != 0 => num::neg((n >> 2) as f64),
            n => (n >> 2) as f64,
        }
    }

    pub fn list(&mut self) -> Vec<u32> {
        // Each takes a character at least: a count that is wrong reserves nothing.
        let count = self.number().min(self.0.len());
        let mut list = Vec::with_capacity(count);
        let mut before = 0;
        for _ in 0..count {
            before += self.wide() as u32;
            list.push(before);
        }
        list
    }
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
    needed: Vec<u32>,
}

/// The places of a class of tables, by the numbers of the facts; 0 is none.
#[derive(Debug, Default)]
struct ClassFacts {
    own: [u32; META + 1],
    /// By the bits of their names.
    fields: Vec<Field>,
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
    callers: Vec<u32>,
    /// Something it relies on, or a function it calls does, is true no more.
    unsound: bool,
}

/// Who stores a value.
#[derive(Clone, Copy, PartialEq, Eq)]
enum By {
    /// Compiled code, which knows what it stores.
    Program,
    Stranger,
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
                match (watch.classes.get_mut(class), tag) {
                    (Some(facts), FIELD) => {
                        let name = Value(from.wide());
                        let slot = layouts[class].iter().position(|key| *key == name);
                        facts.fields.push(Field {
                            name,
                            place,
                            slot: slot.unwrap_or(usize::MAX),
                        });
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
        self.places.push(Place {
            ordered: tag % 2 == 1,
            kind: from.number() as u32,
            broken: false,
            needed: from.list(),
        });
        Some((tag / 2, self.places.len() as u32 - 1))
    }

    /// The bytes it takes, counted the same on every system.
    fn size(&self) -> usize {
        let kinds = self.kinds.iter();
        let kinds = kinds.map(|k| 12 + 2 * k.texts.len() + k.tables.len() + k.functions.len());
        let places = self.places.iter().map(|p| 8 + p.needed.len());
        let classes = self.classes.iter().map(|c| 12 + 6 * c.fields.len());
        let functions = self.functions.iter();
        let functions = functions.map(|f| 24 + f.params.len() + f.callers.len());
        let words = kinds.sum::<usize>() + places.sum::<usize>() + classes.sum::<usize>();
        4 * (words + functions.sum::<usize>() + 2 * self.variables.len())
    }

    /// A place's fact is true no more: the functions that rely on it and all that lead to them are unsound. Each is
    /// marked once in the life of a program. True if any was.
    fn break_place(&mut self, place: u32) -> bool {
        let own = &mut self.places[place as usize];
        if std::mem::replace(&mut own.broken, true) {
            return false;
        }
        let needed = std::mem::take(&mut own.needed);
        self.mark(needed)
    }

    fn mark(&mut self, mut next: Vec<u32>) -> bool {
        let mut any = false;
        while let Some(f) = next.pop() {
            if let Some(facts) = self.functions.get_mut(f as usize)
                && !std::mem::replace(&mut facts.unsound, true)
            {
                any = true;
                next.append(&mut facts.callers);
            }
        }
        any
    }
}

impl Kind {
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
        if flags & COMPILED == 0 {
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
        facts.callers = from.list();
        facts
    }
}

/// The number of a table's class; 0 is one nobody knows.
fn class_of(layout: u32) -> u32 {
    layout & !PLAIN
}

impl Vm {
    /// Whether anything is asked of what strangers store.
    #[inline(always)]
    pub fn is_watching(&self) -> bool {
        self.watched().is_some()
    }

    #[inline(always)]
    fn watched(&self) -> Option<&'static Watched> {
        self.x.program.loading?.watched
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
        self.fits_by(By::Stranger, watch, kind, value)
    }

    fn fits_by(&self, by: By, watch: &Watch, kind: u32, value: Value) -> bool {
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
                && (has(ANY_FUNCTION) || self.fits_function(by, watch, kind, value));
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
            return texts.any(|text| self.raw_eq(*text, value));
        }
        let begins = |text: &Value| {
            let (mut own, mut other) = ([0; 8], [0; 8]);
            let text = self.bytes(*text, &mut own);
            self.bytes(value, &mut other).starts_with(text)
        };
        kind.allows & BEGINNING == 0 || texts.any(begins)
    }

    fn fits_function(&self, by: By, watch: &Watch, kind: &Kind, value: Value) -> bool {
        let func = &self.funcs[value.at()];
        let number = match func.proto.checked_sub(NATIVE) {
            // Each wrapped coroutine and each `gmatch` is a function of its own, about which the compiler knows more.
            Some(_) if func.up[0] != NIL && by == By::Stranger => return false,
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
        let compiled = facts.flags & COMPILED != 0;
        !func.fresh && (!compiled || self.fits(watch, facts.globals, Value::table(func.env)))
    }

    // --- what strangers store -------------------------------------------------------------------------------

    /// A stranger is about to store `t[key] = value`, past all metamethods. The key is neither nil nor NaN.
    #[inline]
    pub fn stray(&mut self, t: Value, key: Value, value: Value) -> R<()> {
        if self.tables[t.at()].layout != 0 && self.is_watching() {
            return self.stray_far(t, key, value);
        }
        Ok(())
    }

    #[inline(never)]
    fn stray_far(&mut self, t: Value, mut key: Value, value: Value) -> R<()> {
        if key.is_long() {
            key = self.canonical(key)?;
        }
        let class = class_of(self.tables[t.at()].layout) as usize;
        self.watching(|vm, watch| {
            let facts = &watch.classes[class];
            let (items, others) = (facts.own[ITEMS], facts.own[OTHERS]);
            let (all, keys) = (facts.own[ANY_NAME], facts.own[KEYS]);
            if key.is_num() {
                vm.hold_against(watch, items, value);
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
            self.give_up(watch, place);
        }
    }

    /// From here on a place may hold anything.
    fn give_up(&mut self, watch: &mut Watch, place: u32) {
        if place != 0 && watch.break_place(place) {
            self.note_break(watch);
        }
    }

    /// Some function is unsound from here on. The first time, what code expects to be set by now, and is not, may never
    /// be: the order in which the program does things is not certain any more.
    fn note_break(&mut self, watch: &mut Watch) {
        if std::mem::replace(&mut self.x.broken, true) {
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
            if !set[place as usize] {
                watch.break_place(place);
            }
        }
    }

    /// A stranger is about to give a table another metatable, or none.
    pub fn stray_meta(&mut self, t: Value, meta: Value) -> R<()> {
        let class = class_of(self.tables[t.at()].layout) as usize;
        if class == 0 || !self.is_watching() {
            return Ok(());
        }
        self.watching(|vm, watch| {
            let place = watch.classes[class].own[META];
            vm.hold_against(watch, place, meta);
        })
    }

    /// A stranger is about to clear a table: every key loses its value.
    pub fn stray_clear(&mut self, t: Value) -> R<()> {
        let class = class_of(self.tables[t.at()].layout) as usize;
        if class == 0 || !self.is_watching() {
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

    /// A value is about to come from strangers to one of the places that are no table's.
    pub fn stray_special(&mut self, special: usize, value: Value) -> R<()> {
        self.watching(|vm, watch| vm.hold_against(watch, watch.specials[special], value))
    }

    /// A stranger is about to give a function other globals.
    pub fn stray_globals(&mut self, f: Value, env: Value) -> R<()> {
        let proto = self.funcs[f.at()].proto;
        if proto >= super::dynamic::LOADED {
            return Ok(());
        }
        self.watching(|vm, watch| {
            let Some(facts) = watch.functions.get(proto as usize) else {
                return;
            };
            let compiled = facts.flags & COMPILED != 0;
            if compiled && !vm.fits(watch, facts.globals, env) && watch.mark(vec![proto]) {
                vm.note_break(watch);
            }
        })
    }

    // --- may it run as compiled -----------------------------------------------------------------------------

    /// Whether a stranger's call of a function of the program may run its compiled code: it relies on nothing that is
    /// true no more, and what it is given is what the compiler reckoned with.
    pub fn may_run(&mut self, f: Value, a: super::Args) -> R<bool> {
        let proto = self.funcs[f.at()].proto as usize;
        self.watching(|vm, watch| {
            let Some(facts) = watch.functions.get(proto) else {
                return false;
            };
            let runs = facts.flags & (COMPILED | ONCE | ASKS_CALLER) == COMPILED;
            if !runs || facts.unsound || !vm.is_ordinary(watch, f) {
                return false;
            }
            let count = facts.params.len();
            let mut params = facts.params.iter().enumerate();
            if !params.all(|(i, kind)| vm.fits(watch, *kind, vm.arg(a, i))) {
                return false;
            }
            let extra = a.n.saturating_sub(count);
            let known = extra >= facts.extra_min
                && (facts.extra_end == 0 || extra < facts.extra_end)
                && (count..count + extra).all(|i| vm.fits(watch, facts.extra, vm.arg(a, i)));
            facts.flags & VARARG == 0 || known
        })
    }

    /// Whether a compiled function must be left: strangers may just have run.
    #[inline(always)]
    pub fn leaves(&self, f: u32) -> bool {
        self.x.broken && self.is_unsound(f)
    }

    #[cold]
    #[inline(never)]
    fn is_unsound(&self, f: u32) -> bool {
        let watch = self.x.watch.as_ref();
        watch.is_some_and(|watch| watch.functions[f as usize].unsound)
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
        place == 0 || own.broken || unset || self.fits_by(By::Program, watch, own.kind, value)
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
    use super::*;

    #[test]
    fn numbers_come_back_as_they_were_written_in_characters_a_literal_can_hold() {
        let numbers = [0, 1, 31, 32, 1000, u64::from(u32::MAX), u64::MAX];
        let floats = [
            0.0,
            5.0,
            -5.0,
            0.5,
            1e300,
            f64::INFINITY,
            -2_251_799_813_685_248.0,
        ];
        let mut out = Writer::default();
        numbers.iter().for_each(|n| out.wide(*n));
        floats.iter().for_each(|n| out.float(*n));
        out.list(&[2, 3, 1000]);
        let written = out.done();
        assert!(written.iter().all(u8::is_ascii_graphic));
        assert!(!written.iter().any(|c| b"\"\\'".contains(c)));
        let mut from = Reader::new(written.leak());
        assert_eq!(numbers.map(|_| from.wide()), numbers);
        assert_eq!(floats.map(|_| from.float()), floats);
        assert_eq!(from.list(), [2, 3, 1000]);
        assert_eq!((from.wide(), from.list()), (0, Vec::new()), "past the end");
    }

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
        let function = |callers: &[u32]| FunctionFacts {
            flags: COMPILED,
            callers: callers.to_vec(),
            ..FunctionFacts::default()
        };
        let mut watch = Watch {
            places: vec![
                Place::default(),
                Place {
                    needed: vec![2],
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
