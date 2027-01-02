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
use super::codec::{Functions, Reader, Writer};
use super::error::R;
use super::fuel::FUEL;
use super::gc::Observers;
use super::lib::LOADERS;
use super::value::{FALSE, NIL, TRUE, Value};
use super::{GLOBALS, HOSTED, NATIVE, PLAIN, Tm, Vm};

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

/// The count of marks in a state where no function is unsound. Each function is marked once at most, so the count never
/// gets around to a value it had.
pub const UNMARKED: u32 = 1;
/// No count of marks: who holds it asks again at every place.
const ASK_AGAIN: u32 = 0;

/// How many entries of tables are looked at in vain in the life of a state: some milliseconds of work.
const REFUSALS: usize = 1 << 20;

/// How many tables are looked at for one: its metatable, the metatable of that, and so on. A script can make such a chain
/// of any length, and each takes native stack.
const LINKS: usize = 8;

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
/// Syntactically pure as an `xpcall` error handler (zero calls, globals, metamethods, loops, or allocations).
pub const FRAME_BLIND: usize = 512;
/// Whoever it is may resume a coroutine that waits in it: its code takes whatever that brings.
pub const TAKES_ANY: usize = 1024;
/// It was left to the evaluator when the program was compiled: a call of it goes there and is no surprise.
pub const EVALUATED: usize = 2048;
/// Somebody who asked was told that it runs again though it was to run once. The runtime's own: no program says so.
const TOLD: u16 = 1 << 15;

// Lists of functions others refer to: none, those that call what may be any function, and those that read by it.
pub const NOBODY: usize = 0;
pub const CALL_ANYONE: usize = 1;
pub const THROUGH_ANYONE: usize = 2;
pub const COMMON: usize = 3;

/// The number, among the functions of a kind, of those that do what the host promised with some number: past the
/// library's.
pub const fn promised(promise: u32) -> u32 {
    2 * (super::lib::FUNCTIONS as u32 + 1 + promise) + 1
}

/// How many there are of everything in the facts: they begin with it, so the room they take is known, to the byte,
/// before any of it is allocated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Room {
    pub kinds: usize,
    /// The texts and the numbers of tables and functions of all kinds.
    pub texts: usize,
    pub numbers: usize,
    pub lists: usize,
    pub places: usize,
    pub fields: usize,
    pub variables: usize,
    pub functions: usize,
    pub params: usize,
}

impl Room {
    fn counts(&mut self) -> [&mut usize; 9] {
        [
            &mut self.kinds,
            &mut self.texts,
            &mut self.numbers,
            &mut self.lists,
            &mut self.places,
            &mut self.fields,
            &mut self.variables,
            &mut self.functions,
            &mut self.params,
        ]
    }

    pub fn write(mut self, out: &mut Writer) {
        self.counts()
            .into_iter()
            .for_each(|count| out.number(*count));
    }

    /// Each takes a character at least: a count that is wrong reserves no more than that.
    pub fn read(from: &mut Reader) -> Room {
        let (mut room, most) = (Room::default(), from.left());
        for count in room.counts() {
            *count = from.number().min(most);
        }
        room
    }

    /// The bytes all of it takes, with `classes` classes: the same on every system.
    pub fn bytes(&self, classes: usize) -> usize {
        self.kinds
            .saturating_mul(size_of::<Kind>())
            .saturating_add(self.texts.saturating_mul(size_of::<Value>()))
            .saturating_add(
                self.numbers
                    .saturating_add(self.params)
                    .saturating_mul(size_of::<u32>()),
            )
            .saturating_add(self.lists.saturating_mul(size_of::<List>()))
            .saturating_add(
                self.places
                    .saturating_add(1)
                    .saturating_mul(size_of::<Place>()),
            )
            .saturating_add(classes.saturating_mul(size_of::<ClassFacts>()))
            .saturating_add(self.fields.saturating_mul(size_of::<Field>()))
            .saturating_add(self.variables.saturating_mul(size_of::<Variable>()))
            .saturating_add(self.functions.saturating_mul(size_of::<FunctionFacts>()))
    }
}

const _: () =
    assert!(size_of::<Kind>() == 48 && size_of::<Place>() == 12 && size_of::<List>() == 12);
const _: () = assert!(
    size_of::<ClassFacts>() == 36 && size_of::<Field>() == 16 && size_of::<Variable>() == 12
);
const _: () = assert!(size_of::<FunctionFacts>() == 32);

/// Some of a list all of a sort share.
#[derive(Clone, Copy, Debug, Default)]
struct Range {
    from: u32,
    to: u32,
}

impl Range {
    fn since<T>(from: usize, all: &[T]) -> Range {
        Range {
            from: from as u32,
            to: all.len() as u32,
        }
    }

    fn of<T>(self, all: &[T]) -> &[T] {
        all.get(self.from as usize..self.to as usize)
            .unwrap_or_default()
    }
}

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
    /// Where the host has the functions of which it promised what they do: the table, the name, and the number of that.
    pub promises: &'static [(Value, Value, u32)],
    /// Its functions, for the evaluator.
    pub code: &'static [u8],
    /// The number of the first text places go by.
    pub texts: u32,
    /// How each function is entered through its value.
    pub entries: &'static [(Entry, Quick)],
}

/// What a place may hold.
#[derive(Debug, Default)]
#[repr(align(8))]
struct Kind {
    low: f64,
    high: f64,
    allows: u32,
    texts: Range,
    /// The classes of tables, by number, and the functions: twice their number, plus one for the library's and those of
    /// the host by what it [`promised`].
    tables: Range,
    functions: Range,
}

/// A list of functions, as it was written: it matters only once a fact is true no more.
#[derive(Clone, Copy, Debug, Default)]
struct List {
    /// Where it is among the characters of the facts.
    at: Range,
    /// All in it are unsound, and all that lead to them.
    marked: bool,
}

/// A captured variable: its place, and where it is among the static values, plus one.
#[derive(Clone, Copy, Debug, Default)]
struct Variable {
    number: u32,
    place: u32,
    at: u32,
}

/// A place whose fact some compiled function relies on.
#[derive(Debug, Default)]
struct Place {
    kind: u32,
    /// Some code goes by when it was set.
    ordered: bool,
    broken: bool,
    /// The number of the list of those functions.
    needed: u32,
}

/// The places of a class of tables, by the numbers of the facts; 0 is none.
#[derive(Debug, Default)]
struct ClassFacts {
    own: [u32; META + 1],
    /// By the bits of their names.
    fields: Range,
    /// Whether fresh layout-0 host tables may be adopted into this plain class after validating its facts.
    adoptable: bool,
}

#[inline(always)]
fn mix_u64(x: u64, seed: u64) -> u64 {
    let mut v = x ^ seed;
    v = (v ^ (v >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    v = (v ^ (v >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    v ^ (v >> 31)
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SeededBuildHasher(u64);

impl SeededBuildHasher {
    #[inline]
    pub(super) const fn new(seed: u64) -> Self {
        Self(seed)
    }
}

pub(super) struct SeededHasher(u64);

impl std::hash::BuildHasher for SeededBuildHasher {
    type Hasher = SeededHasher;

    #[inline]
    fn build_hasher(&self) -> SeededHasher {
        SeededHasher(self.0)
    }
}

impl std::hash::Hasher for SeededHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = mix_u64(h ^ u64::from(b), 0x9e37_79b9_7f4a_7c15);
        }
        self.0 = h;
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = mix_u64(i as u64, self.0);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = mix_u64(i, self.0);
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = mix_u64(u64::from(i), self.0);
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct IndexBuildHasher(u64);

impl IndexBuildHasher {
    #[inline]
    const fn new(seed: u64) -> Self {
        Self(seed)
    }
}

struct IndexHasher(u64);

impl std::hash::BuildHasher for IndexBuildHasher {
    type Hasher = IndexHasher;

    #[inline]
    fn build_hasher(&self) -> IndexHasher {
        IndexHasher(self.0)
    }
}

impl std::hash::Hasher for IndexHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        let prod = u128::from((i as u64) ^ self.0) * 0x9e37_79b9_7f4a_7c15;
        self.0 = (prod as u64) ^ ((prod >> 64) as u64);
    }
}

#[inline]
fn min_full_cap_for_len(len: usize) -> usize {
    match len {
        0 => 0,
        1..=3 => 3,
        4..=7 => 7,
        _ => {
            let buckets = (len + len / 7 + usize::from(!len.is_multiple_of(7))).next_power_of_two();
            (buckets / 8) * 7
        }
    }
}

/// `HashMap` wrapper tracking the high-water full capacity allocated since the last allocation or shrink,
/// so tombstones left by removals never undercount backing bucket memory and full-sized maps never overcount.
#[derive(Debug)]
struct TrackedMap<K, V, S> {
    inner: std::collections::HashMap<K, V, S>,
    full_cap: usize,
}

impl<K, V, S: Default> Default for TrackedMap<K, V, S> {
    fn default() -> Self {
        Self::with_hasher(S::default())
    }
}

impl<K, V, S> TrackedMap<K, V, S> {
    fn with_hasher(hasher: S) -> Self {
        Self {
            inner: std::collections::HashMap::with_hasher(hasher),
            full_cap: 0,
        }
    }

    fn with_capacity_and_hasher(cap: usize, hasher: S) -> Self
    where
        S: std::hash::BuildHasher,
    {
        let inner = std::collections::HashMap::with_capacity_and_hasher(cap, hasher);
        let full_cap = inner.capacity();
        Self { inner, full_cap }
    }

    #[inline]
    fn bytes(&self, entry_bytes: usize) -> usize {
        let full = self.full_cap;
        if full == 0 {
            0
        } else {
            // `HashMap` (hashbrown) allocates 4 or 8 buckets for `full < 8` (`full + 1` for exact full_cap 3/7)
            // and `(full / 7) * 8` buckets for `full >= 8`, plus 1 control byte per bucket and 16 group bytes.
            let buckets = if full < 8 {
                (full + 1).next_power_of_two().max(4)
            } else {
                (full + full / 7).next_power_of_two()
            };
            buckets * (entry_bytes + 1) + 16
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.inner.len()
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    #[inline]
    fn clear(&mut self) {
        self.inner.clear();
    }

    fn reset(&mut self, hasher: S) {
        self.inner = std::collections::HashMap::with_hasher(hasher);
        self.full_cap = 0;
    }
}

impl<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher> TrackedMap<K, V, S> {
    #[inline]
    fn get(&self, key: &K) -> Option<&V> {
        self.inner.get(key)
    }

    #[inline]
    fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.inner.get_mut(key)
    }

    #[inline]
    fn contains_key(&self, key: &K) -> bool {
        self.inner.contains_key(key)
    }

    #[inline]
    fn insert(&mut self, key: K, value: V) -> Option<V> {
        let old = self.inner.insert(key, value);
        self.full_cap = self.full_cap.max(self.inner.capacity());
        old
    }

    #[inline]
    fn remove(&mut self, key: &K) -> Option<V> {
        self.inner.remove(key)
    }

    fn shrink_to_fit(&mut self) {
        self.inner.shrink_to_fit();
        let min_full = min_full_cap_for_len(self.inner.len());
        if min_full == 0 {
            self.full_cap = 0;
        } else if min_full < self.full_cap {
            self.full_cap = min_full.max(self.inner.capacity());
        }
    }
}

type IndexMap<V> = TrackedMap<usize, V, IndexBuildHasher>;
type ValueMap<K, V> = TrackedMap<K, V, SeededBuildHasher>;

const ORDER_KEY_BYTES: usize = 16;
const ORDER_MAP_ENTRY_BYTES: usize = 40;
const TABLE_ORDER_BOX_BYTES: usize = 160;
const SLOT_MAP_ENTRY_BYTES: usize = 16;
const HASH_MAP_ENTRY_BYTES: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OrderKey {
    Slot(u32),
    Hash(Value),
    Dead,
}

const _: () = assert!(size_of::<OrderKey>() <= ORDER_KEY_BYTES);

/// Zero-allocation packed insertion order for open-mode slotted tables with up to 25 keys in slots `0..32`
/// and no hash keys.
#[derive(Clone, Copy, Debug)]
pub(super) struct CompactOrder {
    mask: u32,
    len: u8,
    cap: u8,
    slots: [u64; 2],
}

const COMPACT_MAX_SLOTS: usize = 32;
const COMPACT_MAX_LEN: usize = 25;

impl CompactOrder {
    #[inline]
    fn bits(self) -> u128 {
        u128::from(self.slots[0]) | (u128::from(self.slots[1]) << 64)
    }

    #[inline]
    fn pack_bits(bits: u128) -> [u64; 2] {
        [bits as u64, (bits >> 64) as u64]
    }

    fn from_prefix(order: &[u16], prefix: usize, init_cap: usize) -> Option<Self> {
        let cap = if prefix == 0 {
            init_cap
        } else {
            prefix.next_power_of_two().max(4).max(init_cap)
        };
        if prefix > COMPACT_MAX_LEN
            || cap > 255
            || order[..prefix]
                .iter()
                .any(|&s| (s as usize) >= COMPACT_MAX_SLOTS)
        {
            return None;
        }
        let mut mask = 0u32;
        let mut slots = 0u128;
        for (pos, &s) in order[..prefix].iter().enumerate() {
            mask |= 1u32 << s;
            slots |= u128::from(s) << (pos * 5);
        }
        Some(Self {
            mask,
            len: prefix as u8,
            cap: cap as u8,
            slots: Self::pack_bits(slots),
        })
    }

    #[inline]
    fn slot_at(self, pos: usize) -> usize {
        ((self.bits() >> (pos * 5)) & 0x1f) as usize
    }

    fn position_of(self, slot: usize) -> Option<usize> {
        if slot >= COMPACT_MAX_SLOTS || self.mask & (1u32 << slot) == 0 {
            return None;
        }
        (0..self.len as usize).find(|&pos| self.slot_at(pos) == slot)
    }

    /// Appends `slot` if absent, running in-register rehash if `len == cap`. Returns `false` if upgrade to `Large` is needed.
    fn note_slot(&mut self, slot: usize, mut is_live: impl FnMut(usize) -> bool) -> bool {
        if slot >= COMPACT_MAX_SLOTS {
            return false;
        }
        if self.mask & (1u32 << slot) != 0 {
            return true;
        }
        if self.len == self.cap {
            let mut new_slots = 0u128;
            let mut new_mask = 0u32;
            let mut write = 0usize;
            for pos in 0..self.len as usize {
                let s = self.slot_at(pos);
                if is_live(s) {
                    new_slots |= (s as u128) << (write * 5);
                    new_mask |= 1u32 << s;
                    write += 1;
                }
            }
            let Some(new_cap) =
                luagee_core::table::rehash_hash_capacity(write + 1, self.cap as usize)
            else {
                return false;
            };
            if new_cap > 255 || write >= COMPACT_MAX_LEN {
                return false;
            }
            self.slots = Self::pack_bits(new_slots);
            self.mask = new_mask;
            self.len = write as u8;
            self.cap = new_cap as u8;
        }
        if self.len as usize >= COMPACT_MAX_LEN {
            return false;
        }
        let bits = self.bits() | ((slot as u128) << (self.len as usize * 5));
        self.slots = Self::pack_bits(bits);
        self.mask |= 1u32 << slot;
        self.len += 1;
        true
    }

    fn to_large(self, seed: u64) -> TableOrder {
        let len = self.len as usize;
        let hasher = SeededBuildHasher::new(seed);
        let mut entries = Vec::with_capacity(len.max(4));
        let mut slots = ValueMap::with_capacity_and_hasher(len, hasher);
        for pos in 0..len {
            let s = self.slot_at(pos) as u32;
            entries.push(OrderKey::Slot(s));
            slots.insert(s, pos);
        }
        TableOrder {
            entries,
            cap: self.cap as usize,
            slots,
            hashes: ValueMap::with_hasher(hasher),
        }
    }
}

/// Exact per-table insertion order and simulated hash capacity for open-mode slotted tables with
/// more than 25 keys, slots past `0..32`, simulated capacity past 255, or interleaved hash keys (including `GLOBALS`).
#[derive(Debug)]
pub(super) struct TableOrder {
    entries: Vec<OrderKey>,
    cap: usize,
    slots: ValueMap<u32, usize>,
    hashes: ValueMap<Value, usize>,
}

const _: () = {
    assert!(size_of::<(usize, OrderState)>() <= ORDER_MAP_ENTRY_BYTES);
    assert!(size_of::<TableOrder>() <= TABLE_ORDER_BOX_BYTES);
    assert!(size_of::<(u32, usize)>() <= SLOT_MAP_ENTRY_BYTES);
    assert!(size_of::<(Value, usize)>() <= HASH_MAP_ENTRY_BYTES);
};

impl TableOrder {
    fn from_prefix(order: &[u16], prefix: usize, init_cap: usize, seed: u64) -> Self {
        let cap = if prefix == 0 {
            init_cap
        } else {
            prefix.next_power_of_two().max(4).max(init_cap)
        };
        let hasher = SeededBuildHasher::new(seed);
        let mut entries = Vec::with_capacity(prefix.max(4));
        let mut slots = ValueMap::with_capacity_and_hasher(prefix, hasher);
        for (pos, &s) in order[..prefix].iter().enumerate() {
            entries.push(OrderKey::Slot(u32::from(s)));
            slots.insert(u32::from(s), pos);
        }
        Self {
            entries,
            cap,
            slots,
            hashes: ValueMap::with_hasher(hasher),
        }
    }

    fn size(&self) -> usize {
        TABLE_ORDER_BOX_BYTES
            + self.entries.capacity() * ORDER_KEY_BYTES
            + self.slots.bytes(SLOT_MAP_ENTRY_BYTES)
            + self.hashes.bytes(HASH_MAP_ENTRY_BYTES)
    }

    fn index_entry(&mut self, entry: OrderKey, pos: usize) {
        match entry {
            OrderKey::Slot(s) => {
                self.slots.insert(s, pos);
            }
            OrderKey::Hash(k) => {
                self.hashes.insert(k, pos);
            }
            OrderKey::Dead => {}
        }
    }

    fn append(&mut self, entry: OrderKey, is_live: impl FnMut(OrderKey) -> bool) {
        let already = match entry {
            OrderKey::Slot(s) => self.slots.contains_key(&s),
            OrderKey::Hash(k) => self.hashes.contains_key(&k),
            OrderKey::Dead => return,
        };
        if already {
            return;
        }
        if self.entries.len() == self.cap {
            self.rehash(is_live);
        }
        let pos = self.entries.len();
        self.entries.push(entry);
        self.index_entry(entry, pos);
    }

    fn rehash(&mut self, mut is_live: impl FnMut(OrderKey) -> bool) {
        let mut write = 0usize;
        self.slots.clear();
        self.hashes.clear();
        for read in 0..self.entries.len() {
            let entry = self.entries[read];
            if is_live(entry) {
                self.entries[write] = entry;
                self.index_entry(entry, write);
                write += 1;
            }
        }
        self.entries.truncate(write);
        self.cap = luagee_core::table::rehash_hash_capacity(write + 1, self.cap)
            .expect("table order capacity fits in usize");
    }
}

#[derive(Debug)]
pub(super) enum OrderState {
    Compact(CompactOrder),
    Large(Box<TableOrder>),
}

impl OrderState {
    fn from_prefix(order: &[u16], prefix: usize, init_cap: usize, seed: u64) -> Self {
        match CompactOrder::from_prefix(order, prefix, init_cap) {
            Some(compact) => Self::Compact(compact),
            None => Self::Large(Box::new(TableOrder::from_prefix(
                order, prefix, init_cap, seed,
            ))),
        }
    }

    fn size(&self) -> usize {
        match self {
            Self::Compact(_) => 0,
            Self::Large(large) => large.size(),
        }
    }

    fn ensure_large(&mut self, seed: u64) -> &mut TableOrder {
        if let Self::Compact(c) = *self {
            *self = Self::Large(Box::new(c.to_large(seed)));
        }
        match self {
            Self::Large(l) => l,
            Self::Compact(_) => unreachable!(),
        }
    }

    /// The keys that are in no slot, also those that the hash part knows no more.
    pub(super) fn hash_keys(&self) -> impl Iterator<Item = Value> {
        let entries: &[OrderKey] = match self {
            Self::Large(order) => &order.entries,
            Self::Compact(_) => &[],
        };
        entries.iter().filter_map(|entry| match entry {
            OrderKey::Hash(key) => Some(*key),
            OrderKey::Slot(_) | OrderKey::Dead => None,
        })
    }
}

/// Side store for open-mode slotted tables with custom key insertion order (`Table::has_custom_order()`).
#[derive(Debug, Default)]
pub(super) struct Orders {
    map: IndexMap<OrderState>,
    entry_bytes: usize,
    seed: u64,
}

impl Orders {
    pub(super) fn new(seed: u64) -> Self {
        Self {
            map: IndexMap::with_hasher(IndexBuildHasher::new(seed)),
            entry_bytes: 0,
            seed,
        }
    }

    #[inline]
    pub(super) fn size(&self) -> usize {
        self.entry_bytes + self.map.bytes(ORDER_MAP_ENTRY_BYTES)
    }

    #[inline]
    pub(super) fn get(&self, table: usize) -> Option<&OrderState> {
        self.map.get(&table)
    }

    pub(super) fn remove(&mut self, table: usize) -> isize {
        let Some(removed) = self.map.remove(&table) else {
            return 0;
        };
        let freed = removed.size();
        self.entry_bytes -= freed;
        -(freed as isize)
    }

    pub(super) fn shrink(&mut self) {
        if self.map.is_empty() {
            self.map.reset(IndexBuildHasher::new(self.seed));
        } else if self.map.full_cap > 3 && self.map.len().saturating_mul(2) < self.map.full_cap {
            self.map.shrink_to_fit();
        }
    }

    fn insert(&mut self, table: usize, order: OrderState) -> isize {
        let map_before = self.map.bytes(ORDER_MAP_ENTRY_BYTES);
        let added = order.size();
        let removed = self.map.insert(table, order).map_or(0, |old| old.size());
        self.entry_bytes = self.entry_bytes + added - removed;
        let map_after = self.map.bytes(ORDER_MAP_ENTRY_BYTES);
        (added as isize - removed as isize) + (map_after as isize - map_before as isize)
    }

    #[inline]
    fn with_state_mut(&mut self, table: usize, f: impl FnOnce(&mut OrderState, u64)) -> isize {
        let seed = self.seed;
        let Some(state) = self.map.get_mut(&table) else {
            return 0;
        };
        let state_before = state.size();
        f(state, seed);
        let state_after = state.size();
        let delta = state_after as isize - state_before as isize;
        if delta != 0 {
            self.entry_bytes = (self.entry_bytes as isize + delta) as usize;
        }
        delta
    }

    fn with_large_mut(&mut self, table: usize, f: impl FnOnce(&mut TableOrder)) -> isize {
        self.with_state_mut(table, |state, seed| f(state.ensure_large(seed)))
    }

    pub(super) fn scrub_dead_keys(&mut self, table: usize, dead: &[Value]) -> isize {
        self.with_state_mut(table, |state, _| {
            if let OrderState::Large(order) = state {
                for &key in dead {
                    if let Some(pos) = order.hashes.remove(&key) {
                        order.entries[pos] = OrderKey::Dead;
                    }
                }
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Field {
    name: Value,
    place: u32,
    /// Its slot; past the end of any if it is a hash entry.
    slot: u32,
}

/// Resolved non-array order of a slotted table, borrowed once per traversal so walking positions
/// avoids repeating watching/layout/`orders` lookups on every slot.
enum SlottedOrder<'a> {
    /// Non-watching mode: all layout slots `0..names.len()`, followed by `table.entries()`.
    Layout,
    /// Watching mode with canonical order prefix `orders[layout][..prefix]`.
    Canonical(&'a [u16]),
    /// Watching mode with inline compact slot order.
    Compact(CompactOrder),
    /// Watching mode with heap-allocated large order (`entries`, `slots`, `hashes`).
    Large(&'a TableOrder),
    /// Watching mode with `has_custom_order()` set but no order map entry.
    Empty,
}

/// Borrowed view of a slotted table's non-array entries with its order resolved once.
struct SlottedEntries<'a> {
    table: &'a super::table::Table,
    names: &'a [Value],
    /// Global static slots when `t == GLOBALS`, or `None` to read from `table.slot(s)`.
    globals: Option<&'a [Value]>,
    seed: super::Seed,
    order: SlottedOrder<'a>,
}

impl<'a> SlottedEntries<'a> {
    #[inline(always)]
    fn slot_val(&self, slot: usize) -> Value {
        match self.globals {
            Some(globals) => globals[slot],
            None => self.table.slot(slot),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self.order {
            SlottedOrder::Layout => self.names.len() + self.table.hash_len as usize,
            SlottedOrder::Canonical(canonical) => canonical.len(),
            SlottedOrder::Compact(c) => c.len as usize,
            SlottedOrder::Large(order) => order.entries.len(),
            SlottedOrder::Empty => 0,
        }
    }

    #[inline]
    fn non_dead_len(&self) -> usize {
        match self.order {
            SlottedOrder::Large(order) => order.slots.len() + order.hashes.len(),
            _ => self.len(),
        }
    }

    fn position_of(&self, vm: &Vm, key: Value) -> Option<usize> {
        match self.order {
            SlottedOrder::Layout => {
                if let Some(slot) = self.names.iter().position(|&n| n == key) {
                    return Some(slot);
                }
                self.table
                    .find(key, self.seed)
                    .map(|at| self.names.len() + at)
            }
            SlottedOrder::Canonical(canonical) => vm
                .slot_of(self.table.layout, key)
                .and_then(|s| canonical.iter().position(|&c| c as usize == s)),
            SlottedOrder::Compact(c) => vm
                .slot_of(self.table.layout, key)
                .and_then(|s| c.position_of(s)),
            SlottedOrder::Large(order) => match vm.slot_of(self.table.layout, key) {
                Some(slot) => order.slots.get(&(slot as u32)).copied(),
                None => order.hashes.get(&key).copied(),
            },
            SlottedOrder::Empty => None,
        }
    }

    /// Visits every position in `start..self.len()` in exact order, passing `(pos, Some((k, v)))`
    /// for live/nil entries and `(pos, None)` for dead placeholders (`OrderKey::Dead`).
    #[inline(always)]
    fn try_for_each_from<B>(
        &self,
        start: usize,
        mut f: impl FnMut(usize, Option<(Value, Value)>) -> std::ops::ControlFlow<B>,
    ) -> std::ops::ControlFlow<B> {
        match self.order {
            SlottedOrder::Layout => {
                let n = self.names.len();
                for (pos, &name) in self.names.iter().enumerate().skip(start) {
                    f(pos, Some((name, self.slot_val(pos))))?;
                }
                let hash_start = start.saturating_sub(n);
                for (offset, entry) in self.table.entries().iter().enumerate().skip(hash_start) {
                    f(n + offset, Some((entry.key, entry.value)))?;
                }
            }
            SlottedOrder::Canonical(canonical) => {
                if let Some(slice) = canonical.get(start..) {
                    for (offset, &slot) in slice.iter().enumerate() {
                        let s = slot as usize;
                        f(start + offset, Some((self.names[s], self.slot_val(s))))?;
                    }
                }
            }
            SlottedOrder::Compact(c) => {
                for pos in start..c.len as usize {
                    let s = c.slot_at(pos);
                    f(pos, Some((self.names[s], self.slot_val(s))))?;
                }
            }
            SlottedOrder::Large(order) => {
                let (table, names, seed) = (self.table, self.names, self.seed);
                if let Some(slice) = order.entries.get(start..) {
                    for (offset, &entry) in slice.iter().enumerate() {
                        let pos = start + offset;
                        match entry {
                            OrderKey::Slot(s) => {
                                let s = s as usize;
                                f(pos, Some((names[s], self.slot_val(s))))?;
                            }
                            OrderKey::Hash(k) => {
                                f(pos, Some((k, table.hashed(k, seed))))?;
                            }
                            OrderKey::Dead => {
                                f(pos, None)?;
                            }
                        }
                    }
                }
            }
            SlottedOrder::Empty => {}
        }
        std::ops::ControlFlow::Continue(())
    }
}

#[derive(Debug, Default)]
struct FunctionFacts {
    params: Range,
    extra: u32,
    extra_min: u32,
    /// One more than the most there may be; 0 when there is no limit.
    extra_end: u32,
    globals: u32,
    /// The number of the list of its callers.
    callers: u32,
    flags: u16,
    /// Something it relies on, or a function it calls does, is true no more.
    unsound: bool,
    /// The code of a module ran.
    ran: bool,
}

/// The facts of a program, as far as they are still true.
#[derive(Debug, Default)]
pub struct Watch {
    facts: &'static [u8],
    kinds: Vec<Kind>,
    texts: Vec<Value>,
    numbers: Vec<u32>,
    lists: Vec<List>,
    /// By number; place 0 stands for none.
    places: Vec<Place>,
    classes: Vec<ClassFacts>,
    fields: Vec<Field>,
    /// In ascending order.
    variables: Vec<Variable>,
    specials: [u32; SPECIALS],
    functions: Vec<FunctionFacts>,
    params: Vec<u32>,
    /// How many entries of tables have been looked at in vain for whether a table is one the program knows. No fuel
    /// pays for that, and a script may offer the same table again and again.
    refused: usize,
}

impl Watch {
    /// The bytes the facts will take once they are read.
    fn room(facts: &'static [u8], layouts: &'static [&'static [Value]]) -> usize {
        Room::read(&mut Reader::new(facts)).bytes(layouts.len())
    }

    fn read(facts: &'static [u8], layouts: &'static [&'static [Value]]) -> Watch {
        let mut from = Reader::new(facts);
        let room = Room::read(&mut from);
        let mut watch = Watch {
            facts,
            kinds: Vec::with_capacity(room.kinds),
            texts: Vec::with_capacity(room.texts),
            numbers: Vec::with_capacity(room.numbers),
            lists: Vec::with_capacity(room.lists),
            places: Vec::with_capacity(room.places + 1),
            classes: Vec::with_capacity(layouts.len()),
            fields: Vec::with_capacity(room.fields),
            variables: Vec::with_capacity(room.variables),
            specials: [0; SPECIALS],
            functions: Vec::with_capacity(room.functions),
            params: Vec::with_capacity(room.params),
            refused: 0,
        };
        watch.places.push(Place::default());
        for _ in 0..room.kinds {
            let kind = watch.kind(&mut from);
            watch.kinds.push(kind);
        }
        for _ in 0..room.lists {
            let count = from.number().min(from.left());
            let begin = facts.len() - from.left();
            from.skip(count);
            let at = Range {
                from: begin as u32,
                to: (begin + count) as u32,
            };
            watch.lists.push(List { at, marked: false });
        }
        watch
            .classes
            .resize_with(layouts.len(), ClassFacts::default);
        watch.read_classes(&mut from, layouts);
        watch.read_variables(&mut from);
        for i in 0..SPECIALS {
            watch.specials[i] = watch.place(&mut from).map_or(0, |(_, place)| place);
        }
        for _ in 0..room.functions {
            let function = watch.function(&mut from);
            watch.functions.push(function);
        }
        watch.check_room(room, layouts.len());
        watch
    }

    fn check_room(&self, room: Room, classes: usize) {
        debug_assert_eq!(self.kinds.len(), room.kinds);
        debug_assert_eq!(self.texts.len(), room.texts);
        debug_assert_eq!(self.numbers.len(), room.numbers);
        debug_assert_eq!(self.lists.len(), room.lists);
        debug_assert_eq!(self.places.len(), room.places + 1);
        debug_assert_eq!(self.fields.len(), room.fields);
        debug_assert_eq!(self.variables.len(), room.variables);
        debug_assert_eq!(self.functions.len(), room.functions);
        debug_assert_eq!(self.params.len(), room.params);
        debug_assert_eq!(
            self.size(),
            room.bytes(classes),
            "the compiler counted all of it"
        );
    }

    fn read_variables(&mut self, from: &mut Reader) {
        loop {
            let number = from.number() as u32;
            if number == 0 {
                break;
            }
            let place = self.place(from).map_or(0, |(_, place)| place);
            let at = from.number() as u32;
            self.variables.push(Variable {
                number: number - 1,
                place,
                at,
            });
        }
    }

    fn read_classes(&mut self, from: &mut Reader, layouts: &'static [&'static [Value]]) {
        loop {
            let class = from.number();
            if class == 0 {
                break;
            }
            let begin = self.fields.len();
            while let Some((tag, place)) = self.place(from) {
                if tag == FIELD {
                    let name = Value(from.wide());
                    let slot = (from.number() as u32).wrapping_sub(1);
                    debug_assert!(
                        slot == u32::MAX || layouts[class].get(slot as usize) == Some(&name)
                    );
                    self.fields.push(Field { name, place, slot });
                } else if let (Some(facts), true) = (self.classes.get_mut(class), tag <= META) {
                    facts.own[tag] = place;
                }
            }
            self.fields[begin..].sort_unstable();
            if let Some(facts) = self.classes.get_mut(class) {
                facts.fields = Range::since(begin, &self.fields);
            }
        }
        for class in from.list() {
            if let Some(facts) = self.classes.get_mut(class as usize) {
                facts.adoptable = true;
            }
        }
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
            needed: from.number() as u32,
        });
        Some((tag / 2, self.places.len() as u32 - 1))
    }

    fn kind(&mut self, from: &mut Reader) -> Kind {
        let allows = from.number();
        let mut kind = Kind {
            allows: allows as u32,
            low: f64::NEG_INFINITY,
            high: f64::INFINITY,
            ..Kind::default()
        };
        if allows & BOUNDED != 0 {
            (kind.low, kind.high) = (from.float(), from.float());
        }
        if allows & (LISTED | BEGINNING) != 0 {
            let begin = self.texts.len();
            for _ in 0..from.number().min(from.left()) {
                self.texts.push(Value(from.wide()));
            }
            kind.texts = Range::since(begin, &self.texts);
        }
        if allows & ANY_TABLE == 0 {
            kind.tables = self.numbers_of(from);
        }
        if allows & ANY_FUNCTION == 0 {
            kind.functions = self.numbers_of(from);
        }
        kind
    }

    fn numbers_of(&mut self, from: &mut Reader) -> Range {
        let begin = self.numbers.len();
        from.list_into(&mut self.numbers);
        Range::since(begin, &self.numbers)
    }

    fn function(&mut self, from: &mut Reader) -> FunctionFacts {
        let flags = from.number();
        let mut facts = FunctionFacts {
            flags: flags as u16,
            ..FunctionFacts::default()
        };
        if flags & REACHED == 0 {
            return facts;
        }
        let begin = self.params.len();
        loop {
            let kind = from.number();
            if kind == 0 {
                break;
            }
            self.params.push(kind as u32 - 1);
        }
        facts.params = Range::since(begin, &self.params);
        if flags & VARARG != 0 {
            facts.extra = from.number() as u32;
            (facts.extra_min, facts.extra_end) = (from.number() as u32, from.number() as u32);
        }
        facts.globals = from.number() as u32;
        facts.callers = from.number() as u32;
        facts
    }

    /// The bytes it takes, to the last.
    pub(super) fn size(&self) -> usize {
        fn of<T>(all: &Vec<T>) -> usize {
            all.capacity() * size_of::<T>()
        }
        of(&self.kinds)
            + of(&self.texts)
            + of(&self.numbers)
            + of(&self.lists)
            + of(&self.places)
            + of(&self.classes)
            + of(&self.fields)
            + of(&self.variables)
            + of(&self.functions)
            + of(&self.params)
    }

    /// Whether a function may be given anything, and any number of that.
    fn takes_anything(&self, facts: &FunctionFacts) -> bool {
        let allows_anything = |kind: u32| self.kinds[kind as usize].allows_anything();
        let extra = usize::from(facts.flags) & VARARG == 0
            || facts.extra_min == 0 && facts.extra_end == 0 && allows_anything(facts.extra);
        let mut params = facts.params.of(&self.params).iter();
        extra && params.all(|kind| allows_anything(*kind))
    }

    fn fields(&self, class: usize) -> &[Field] {
        self.classes[class].fields.of(&self.fields)
    }

    fn variable(&self, number: usize) -> u32 {
        let found = self
            .variables
            .binary_search_by_key(&(number as u32), |own| own.number);
        found.map_or(0, |at| self.variables[at].place)
    }

    /// A place's fact is true no more: the functions that rely on it and all that lead to them are unsound. Each is
    /// marked once in the life of a program. True if any was: that has to be counted ([`Vm::count_mark`]).
    #[must_use]
    fn break_place(&mut self, place: u32) -> bool {
        let own = &mut self.places[place as usize];
        if std::mem::replace(&mut own.broken, true) {
            return false;
        }
        let list = self.functions.len() as u32 + own.needed;
        self.mark(list)
    }

    /// Marks a function, or by a number past them all a list of some, and all that lead there. Each list is read once in
    /// the life of a program. True if any function was marked: that has to be counted ([`Vm::count_mark`]).
    #[must_use]
    fn mark(&mut self, first: u32) -> bool {
        let (mut any, mut next) = (false, vec![first]);
        while let Some(f) = next.pop() {
            let list = match self.functions.get_mut(f as usize) {
                Some(facts) => {
                    if std::mem::replace(&mut facts.unsound, true) {
                        continue;
                    }
                    any = true;
                    facts.callers
                }
                None => f - self.functions.len() as u32,
            };
            if let Some(list) = self.lists.get_mut(list as usize)
                && !std::mem::replace(&mut list.marked, true)
            {
                Functions::new(list.at.of(self.facts)).read_into(&mut next);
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
            .filter(|facts| facts.unsound && usize::from(facts.flags) & REACHED != 0)
            .count()
    }

    fn describe(&self, place: u32, value: Value, globals: u32) -> Broken {
        let (what, name) = self.name(place, globals);
        Broken {
            place: what,
            name,
            was: self.kinds[self.places[place as usize].kind as usize].describe(self),
            value,
        }
    }

    fn name(&self, place: u32, globals: u32) -> (&'static str, Option<Value>) {
        for (class, facts) in self.classes.iter().enumerate() {
            let is_global = class as u32 == globals;
            if let Some(field) = self.fields(class).iter().find(|field| field.place == place) {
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
    /// Whether there is no value it does not allow.
    fn allows_anything(&self) -> bool {
        const TAGS: usize = ANY_TABLE - 1;
        const ALL: usize =
            TAGS | ANY_TABLE | ANY_FUNCTION | FRACTIONS | NEGATIVE_ZERO | NOT_A_NUMBER;
        self.allows as usize & (ALL | BOUNDED | LISTED | BEGINNING) == ALL
    }

    fn describe(&self, watch: &Watch) -> Vec<Known> {
        let has = |tag: usize| self.allows as usize & tag != 0;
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
            match (self.texts.of(&watch.texts), has(LISTED)) {
                ([text], true) => known.push(Known::Exactly(*text)),
                _ => known.push(Known::Kind("string")),
            }
        }
        if has(HAS_TABLE) {
            known.push(Known::Kind("table"));
        }
        if has(HAS_FUNCTION) {
            let library = |index: u32| super::lib::describe(Value::func(index));
            known.push(match *self.functions.of(&watch.numbers) {
                [one] if one % 2 == 0 => Known::Function(one / 2),
                [one] => library(one / 2)
                    .map_or(Known::Kind("function of the host"), |(library, name)| {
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

    fn allows_number(&self, n: f64) -> bool {
        if n.is_nan() {
            return self.allows as usize & NOT_A_NUMBER != 0;
        }
        let whole = n.trunc() == n;
        let negative_zero = n == 0.0 && n.is_sign_negative();
        n >= self.low
            && n <= self.high
            && (whole || self.allows as usize & FRACTIONS != 0)
            && (!negative_zero || self.allows as usize & NEGATIVE_ZERO != 0)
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
                self.admit(Watch::room(watched.facts, self.x.program.layouts))?;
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
        self.fits_with_pending(watch, kind, value, &[])
    }

    fn fits_with_pending(
        &self,
        watch: &Watch,
        kind: u32,
        value: Value,
        pending: &[(usize, u32)],
    ) -> bool {
        let Some(kind) = watch.kinds.get(kind as usize) else {
            return false;
        };
        let has = |tag: usize| kind.allows as usize & tag != 0;
        if value.is_num() {
            return has(HAS_NUMBER) && kind.allows_number(value.f());
        }
        if value.is_table() {
            let class = pending
                .iter()
                .find_map(|&(idx, planned)| (idx == value.at()).then_some(planned))
                .unwrap_or_else(|| class_of(self.tables[value.at()].layout));
            return has(HAS_TABLE)
                && (has(ANY_TABLE)
                    || kind.tables.of(&watch.numbers).binary_search(&class).is_ok());
        }
        if value.is_func() {
            return has(HAS_FUNCTION)
                && (has(ANY_FUNCTION) || self.fits_function(watch, kind, value));
        }
        if value.is_str() {
            return has(HAS_STRING) && self.fits_text(watch, kind, value);
        }
        match value {
            NIL => has(HAS_NIL),
            FALSE => has(HAS_FALSE),
            TRUE => has(HAS_TRUE),
            _ if value.is_user() => has(HAS_USER),
            _ => has(HAS_THREAD),
        }
    }

    /// Returns the unique adoptable plain class expected by `kind`, if any.
    fn adoptable_class(&self, watch: &Watch, kind: u32) -> Option<u32> {
        let kind = watch.kinds.get(kind as usize)?;
        if kind.allows as usize & (HAS_TABLE | ANY_TABLE) != HAS_TABLE {
            return None;
        }
        let mut found = None;
        for &class in kind.tables.of(&watch.numbers) {
            let eligible = class != 0
                && watch
                    .classes
                    .get(class as usize)
                    .is_some_and(|f| f.adoptable)
                && self
                    .x
                    .program
                    .layouts
                    .get(class as usize)
                    .is_some_and(|slots| slots.is_empty());
            if eligible {
                if found.is_some() {
                    return None;
                }
                found = Some(class);
            }
        }
        found
    }

    fn place_allows(
        &self,
        watch: &Watch,
        place: u32,
        value: Value,
        pending: &[(usize, u32)],
    ) -> bool {
        if place == 0 {
            return true;
        }
        let own = &watch.places[place as usize];
        own.broken || self.fits_with_pending(watch, own.kind, value, pending)
    }

    /// Read-only validation that `table_val` (layout 0) satisfies every watched invariant of plain
    /// adoptable `class`, recursively planning adoption for its metatable when required. `room`: how many
    /// entries and watched fields may still be looked at.
    fn can_adopt_table(
        &self,
        watch: &Watch,
        table_val: Value,
        class: u32,
        pending: &mut Vec<(usize, u32)>,
        room: &mut usize,
    ) -> bool {
        if !table_val.is_table() || table_val.at() == 0 || table_val == GLOBALS {
            return false;
        }
        let idx = table_val.at();
        if let Some(&(_, planned)) = pending.iter().find(|&&(t, _)| t == idx) {
            return planned == class;
        }
        let table = &self.tables[idx];
        if table.layout != 0 {
            return false;
        }
        let Some(facts) = watch.classes.get(class as usize) else {
            return false;
        };
        if !facts.adoptable
            || self
                .x
                .program
                .layouts
                .get(class as usize)
                .is_none_or(|slots| !slots.is_empty())
        {
            return false;
        }
        let fields = watch.fields(class as usize);
        let size = table
            .arr
            .len()
            .saturating_add(table.entries().len())
            .saturating_add(fields.len());
        if pending.len() >= LINKS || size > *room {
            return false;
        }
        *room -= size;
        let saved_len = pending.len();
        pending.push((idx, class));
        let ok = self.can_adopt_contents(watch, table, facts, fields, pending)
            && self.can_adopt_meta(watch, table, facts, pending, room);
        if !ok {
            pending.truncate(saved_len);
        }
        ok
    }

    fn can_adopt_contents(
        &self,
        watch: &Watch,
        table: &super::table::Table,
        facts: &ClassFacts,
        fields: &[Field],
        pending: &[(usize, u32)],
    ) -> bool {
        let (items, others) = (facts.own[ITEMS], facts.own[OTHERS]);
        let (all, keys) = (facts.own[ANY_NAME], facts.own[KEYS]);
        for &val in &table.arr {
            if val != NIL && !self.place_allows(watch, items, val, pending) {
                return false;
            }
        }
        for entry in table.entries() {
            if entry.key == NIL || entry.value == NIL {
                continue;
            }
            if entry.key.is_num() {
                if !self.place_allows(watch, items, entry.value, pending)
                    || (!is_plain_index(entry.key.f())
                        && !self.place_allows(watch, keys, entry.key, pending))
                {
                    return false;
                }
                continue;
            }
            if observes(entry.key)
                && !self.place_allows(watch, watch.specials[OBSERVERS], entry.value, pending)
            {
                return false;
            }
            if entry.key.is_str() {
                if let Ok(at) = fields.binary_search_by_key(&entry.key, |field| field.name)
                    && !self.place_allows(watch, fields[at].place, entry.value, pending)
                {
                    return false;
                }
            } else if !self.place_allows(watch, others, entry.value, pending) {
                return false;
            }
            if !self.place_allows(watch, all, entry.value, pending)
                || !self.place_allows(watch, keys, entry.key, pending)
            {
                return false;
            }
        }
        // Check every watched field (including absent ones, e.g. born `__index` or absent `__newindex`).
        fields.iter().all(|field| {
            let value = table.entry_of(field.name, self.seed).0;
            self.place_allows(watch, field.place, value, pending)
        })
    }

    fn can_adopt_meta(
        &self,
        watch: &Watch,
        table: &super::table::Table,
        facts: &ClassFacts,
        pending: &mut Vec<(usize, u32)>,
        room: &mut usize,
    ) -> bool {
        let meta = match table.meta {
            0 => NIL,
            meta => Value::table(meta),
        };
        if meta != NIL {
            let mode = self.metamethod_of(table.meta, Tm::Mode);
            if mode != NIL && !self.place_allows(watch, watch.specials[OBSERVERS], mode, pending) {
                return false;
            }
            if self.may_be_moded(meta)
                && !self.place_allows(watch, watch.specials[OBSERVERS], TRUE, pending)
            {
                return false;
            }
        }
        let meta_place = facts.own[META];
        if meta_place == 0 || watch.places[meta_place as usize].broken {
            return true;
        }
        let meta_kind = watch.places[meta_place as usize].kind;
        if self.fits_with_pending(watch, meta_kind, meta, pending) {
            return true;
        }
        self.adoptable_class(watch, meta_kind)
            .filter(|&meta_class| {
                let moded = self
                    .watched()
                    .is_some_and(|w| w.moded.binary_search(&meta_class).is_ok());
                !moded || self.place_allows(watch, watch.specials[OBSERVERS], TRUE, pending)
            })
            .is_some_and(|meta_class| self.can_adopt_table(watch, meta, meta_class, pending, room))
    }

    /// Adopts a fresh layout-0 host table (and its metatable if needed) into the unique adoptable plain
    /// class expected by `kind`, atomically stamping `class | PLAIN` only if every invariant holds.
    fn try_adopt_table(&mut self, watch: &mut Watch, kind: u32, value: Value) -> bool {
        if !value.is_table()
            || value.at() == 0
            || value == GLOBALS
            || self.tables[value.at()].layout != 0
        {
            return false;
        }
        let Some(class) = self.adoptable_class(watch, kind) else {
            return false;
        };
        let mut pending = Vec::new();
        let mut room = REFUSALS.saturating_sub(watch.refused);
        if !self.can_adopt_table(watch, value, class, &mut pending, &mut room) {
            watch.refused = REFUSALS - room;
            return false;
        }
        for (idx, adopted) in pending {
            self.tables[idx].layout = adopted | PLAIN;
        }
        true
    }

    fn fits_text(&self, watch: &Watch, kind: &Kind, value: Value) -> bool {
        let mut texts = kind.texts.of(&watch.texts).iter();
        if kind.allows as usize & LISTED != 0 {
            return texts.any(|text| *text == value);
        }
        let begins = |text: &Value| {
            let (mut own, mut other) = ([0; 8], [0; 8]);
            let text = self.bytes(*text, &mut own);
            self.bytes(value, &mut other).starts_with(text)
        };
        kind.allows as usize & BEGINNING == 0 || texts.any(begins)
    }

    fn fits_function(&self, watch: &Watch, kind: &Kind, value: Value) -> bool {
        let func = &self.funcs[value.at()];
        let number = match func.proto.checked_sub(NATIVE) {
            // Each wrapped coroutine and each `gmatch` is a function of its own: of those the program itself makes, the
            // compiler knows what they give.
            Some(_) if func.fresh => return false,
            // Of a host's function nothing is known but what the host promised.
            _ if func.proto == HOSTED => match func.up[1] {
                NIL => return false,
                promise => promised(promise.i() as u32),
            },
            Some(index) => index * 2 + 1,
            None => func.proto * 2,
        };
        kind.functions
            .of(&watch.numbers)
            .binary_search(&number)
            .is_ok()
            && (number % 2 == 1 || self.is_ordinary(watch, value))
    }

    /// Whether a function of the program is one that its compiled code stands for: it captured the variables that code
    /// uses, and its globals are where that code looks for them.
    fn is_ordinary(&self, watch: &Watch, f: Value) -> bool {
        let func = &self.funcs[f.at()];
        let Some(facts) = watch.functions.get(func.proto as usize) else {
            return false;
        };
        let reached = usize::from(facts.flags) & REACHED != 0;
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

    /// `rawset` by the host. If it promised what the function does that it has there when any code begins to run, this is
    /// that one, until it puts something else there: such a function has the number of the promise as its second captured
    /// value. Any that comes later is another.
    pub(crate) fn set_as_promised(&mut self, t: Value, key: Value, value: Value) -> R<()> {
        let promise = match self.x.began {
            false => self.promise_of(t, key),
            true => None,
        };
        let Some(promise) = promise else {
            return self.set_any(t, key, value);
        };
        let before = self.get(t, key);
        // The store itself asks whether the function is the one. If it fails all is as it was.
        let had =
            self.has_promise(before, promise) && !self.is_promised_elsewhere((t, key), before);
        if had {
            self.funcs[before.at()].up[1] = NIL;
        }
        let gets = self.has_promise(value, NIL);
        if gets {
            self.funcs[value.at()].up[1] = promise;
        }
        let set = self.set_any(t, key, value);
        if set.is_err() && gets {
            self.funcs[value.at()].up[1] = NIL;
        }
        if set.is_err() && had {
            self.funcs[before.at()].up[1] = promise;
        }
        set
    }

    /// The number of what the host promised of the function that it has under a name.
    fn promise_of(&self, t: Value, key: Value) -> Option<Value> {
        let mut promises = self.watched()?.promises.iter();
        let promise = promises.find(|(table, name, _)| (*table, *name) == (t, key));
        promise.map(|(_, _, number)| Value::int(i64::from(*number)))
    }

    /// Whether a value is a function of the host with that promise, or with none if it is nil.
    fn has_promise(&self, value: Value, promise: Value) -> bool {
        self.is_hosted(value) && self.funcs[value.at()].up[1] == promise
    }

    /// Whether a function with a promise is also the one under another name of which the host says the same.
    fn is_promised_elsewhere(&self, (t, key): (Value, Value), function: Value) -> bool {
        let promise = self.funcs[function.at()].up[1];
        let promises = self.watched().map_or(&[][..], |watched| watched.promises);
        promises.iter().any(|(table, name, number)| {
            (*table, *name) != (t, key)
                && Value::int(i64::from(*number)) == promise
                && self.get(*table, *name) == function
        })
    }

    fn is_hosted(&self, value: Value) -> bool {
        value.is_func() && self.funcs[value.at()].proto == HOSTED
    }

    /// `rawset` by anybody.
    #[inline]
    pub fn set_any(&mut self, t: Value, key: Value, value: Value) -> R<()> {
        self.check_key(key)?;
        self.put_any(t, key, value)
    }

    /// The same with a key that is neither nil nor NaN.
    #[inline]
    pub fn put_any(&mut self, t: Value, key: Value, value: Value) -> R<()> {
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
            let fields = watch.fields(class);
            let field = fields.binary_search_by_key(&key, |field| field.name);
            let field = field.map_or(0, |at| fields[at].place);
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
        let relied_on = watch.places[place as usize].needed != NOBODY as u32;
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
        self.count_mark();
        self.lose_order(watch);
    }

    /// Functions were marked: every compiled function under way asks at its next check whether it is one of them.
    fn count_mark(&mut self) {
        let marks = self.x.marks.checked_add(1);
        self.x.marks = marks.expect("each function is marked once at most");
        self.x.broken = true;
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
            for field in watch.fields(class) {
                let place = field.place as usize;
                if watch.places[place].ordered && !set[place] {
                    set[place] = self.field_at(t, field) != NIL;
                }
            }
        }
        for Variable { place, at, .. } in &watch.variables {
            let value = (*at as usize).checked_sub(1).map(|at| self.s[at]);
            set[*place as usize] |= value.is_some_and(|value| value != NIL);
        }
        for place in unset {
            if !set[place as usize] && watch.break_place(place) {
                self.count_mark();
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
            if place != 0 {
                let (broken, kind) = {
                    let own = &watch.places[place as usize];
                    (own.broken, own.kind)
                };
                if !broken && !vm.fits(watch, kind, meta) {
                    let moded_ok = vm.adoptable_class(watch, kind).is_none_or(|meta_class| {
                        let moded = vm
                            .watched()
                            .is_some_and(|w| w.moded.binary_search(&meta_class).is_ok());
                        !moded
                            || watch.specials[OBSERVERS] == 0
                            || watch.places[watch.specials[OBSERVERS] as usize].broken
                    });
                    if moded_ok {
                        vm.try_adopt_table(watch, kind, meta);
                    }
                }
            }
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
        for i in 0..watch.fields(class).len() {
            let field = watch.fields(class)[i];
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
            for i in 0..watch.fields(class).len() {
                let place = watch.fields(class)[i].place;
                vm.hold_against(watch, place, NIL);
            }
        })
    }

    /// Code of the program that the evaluator runs is about to set a captured variable.
    pub fn stray_variable(&mut self, var: usize, value: Value) -> R<()> {
        self.watching(|vm, watch| {
            let place = watch.variable(var);
            vm.hold_against(watch, place, value);
        })
    }

    /// Whether a value is one the compiler knows, to the sign of a zero.
    #[cfg(feature = "open")]
    pub(super) fn is_same(&self, value: Value, known: Value) -> bool {
        value == known
    }

    /// A value is about to come to one of the places that are no table's.
    pub fn stray_special(&mut self, special: usize, value: Value) -> R<()> {
        self.watching(|vm, watch| vm.hold_against(watch, watch.specials[special], value))
    }

    /// Whether what a function gives and is given is nothing that compiled code goes by: the program does not have it, or
    /// never gets to it.
    #[cfg(feature = "open")]
    pub(super) fn is_foreign(&self, f: Value) -> bool {
        self.flags_of(f) & REACHED == 0
    }

    /// Whether nothing is known of what a coroutine that waits in a function is given.
    #[cfg(feature = "open")]
    pub(super) fn waits_for_any(&self, f: Value) -> bool {
        let flags = self.flags_of(f);
        flags & REACHED == 0 || flags & TAKES_ANY != 0
    }

    /// What is told of a function: nothing if it is not the program's. The facts are read when something is first held
    /// against them, and compiled code may be left before that: until then one of the program's relies on all it can.
    #[cfg(feature = "open")]
    fn flags_of(&self, f: Value) -> usize {
        let proto = self.funcs[f.at()].proto;
        if proto >= super::dynamic::LOADED {
            return 0;
        }
        let watch = self.x.watch.as_deref();
        let facts = watch.and_then(|watch| watch.functions.get(proto as usize));
        facts.map_or(REACHED, |facts| usize::from(facts.flags))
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
            let Some((reached, globals)) = watch
                .functions
                .get(proto as usize)
                .map(|facts| (usize::from(facts.flags) & REACHED != 0, facts.globals))
            else {
                return;
            };
            if reached && !vm.fits(watch, globals, env) {
                if vm.try_adopt_table(watch, globals, env) {
                    return;
                }
                if watch.mark(proto) {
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
            }
        })
    }

    // --- how it is run --------------------------------------------------------------------------------------

    /// How a call runs that no compiled code vouches for: as compiled if the function relies on nothing that is true no
    /// more, and is given what the compiler reckoned with. `waits`: a coroutine may be suspended in it.
    pub(super) fn way(&mut self, f: Value, a: Args, waits: bool) -> R<Way> {
        let proto = self.funcs[f.at()].proto;
        if proto >= super::dynamic::LOADED || self.is_vetted(f, self.values(a), waits) {
            return Ok(Way::Compiled);
        }
        // The library may be called before what it calls.
        let vouched = self.x.vouched == proto + 1;
        if vouched {
            self.x.vouched = 0;
        }
        self.watching(|vm, watch| vm.way_of(watch, f, a, (vouched, waits)))
    }

    /// Whether a call runs as compiled by what was found at an earlier one of the same function. Its globals are looked at
    /// each time, since there is more than one way to replace them.
    #[inline]
    pub(super) fn is_vetted(&self, f: Value, given: &[Value], waits: bool) -> bool {
        let func = &self.funcs[f.at()];
        func.vetted == self.x.marks
            && func.env == GLOBALS.at() as u32
            && !(waits && func.waits)
            && self.x.trace.xpcall_depth == 0
            && (func.takes_anything || self.takes_given(func.proto, given))
    }

    fn takes_given(&self, proto: u32, given: &[Value]) -> bool {
        let watch = self.x.watch.as_deref();
        watch.is_some_and(|watch| self.takes(watch, &watch.functions[proto as usize], given))
    }

    /// Notes for later calls that a function runs as compiled, as long as it is given what fits.
    fn vet(&mut self, watch: &Watch, f: Value) {
        let func = &mut self.funcs[f.at()];
        if func.env != GLOBALS.at() as u32 {
            return;
        }
        let facts = &watch.functions[func.proto as usize];
        func.takes_anything = watch.takes_anything(facts);
        func.waits = usize::from(facts.flags) & WAITS != 0;
        func.vetted = self.x.marks;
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
        let once = usize::from(facts.flags) & ONCE != 0;
        let is_module = usize::from(facts.flags) & MODULE != 0;
        let first = once && !facts.ran && (is_module || vouched);
        if fresh || once && !first {
            let again = once && !first;
            if again && self.x.explaining.is_on() && facts.flags & TOLD == 0 {
                facts.flags |= TOLD;
                self.explain_another_run(proto as u32);
            }
            self.lose_order(watch);
            return Way::Afresh;
        }
        facts.ran |= first;
        if self.x.trace.xpcall_depth > 0 && !self.x.program.all_traced {
            self.lose_order(watch);
            return Way::Evaluated;
        }
        let may_wait = usize::from(facts.flags) & WAITS != 0;
        let evaluated = usize::from(facts.flags) & EVALUATED != 0;
        if !self.runs(watch, &watch.functions[proto], f, a) {
            self.lose_order(watch);
            return Way::Evaluated;
        }
        if evaluated {
            return Way::Evaluated;
        }
        if !once {
            self.vet(watch, f);
        }
        match waits && may_wait {
            true => Way::Evaluated,
            false => Way::Compiled,
        }
    }

    fn runs(&self, watch: &Watch, facts: &FunctionFacts, f: Value, a: Args) -> bool {
        let compiled =
            usize::from(facts.flags) & (REACHED | ENTERED | ASKS_CALLER) == REACHED | ENTERED;
        if !compiled || facts.unsound || !self.is_ordinary(watch, f) {
            return false;
        }
        self.takes(watch, facts, self.values(a))
    }

    /// Whether a function is given what the compiler reckoned with.
    fn takes(&self, watch: &Watch, facts: &FunctionFacts, given: &[Value]) -> bool {
        let params = facts.params.of(&watch.params);
        let of = |i: usize| given.get(i).copied().unwrap_or(NIL);
        let mut kinds = params.iter().enumerate();
        if !kinds.all(|(i, kind)| self.fits(watch, *kind, of(i))) {
            return false;
        }
        if usize::from(facts.flags) & VARARG == 0 {
            return true;
        }
        let extra = given.get(params.len()..).unwrap_or_default();
        extra.len() >= facts.extra_min as usize
            && (facts.extra_end == 0 || extra.len() < facts.extra_end as usize)
            && extra
                .iter()
                .all(|value| self.fits(watch, facts.extra, *value))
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
                usize::from(facts.flags) & (FINALIZES | ONCE) == FINALIZES
                    && vm.runs(watch, facts, finalizer, a)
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
            facts.is_some_and(|facts| usize::from(facts.flags) & CAPTURES != 0)
        })
    }

    /// Whether `xpcall(..., handler, ...)` requires call-frame tracing while the protected body executes.
    pub(crate) fn handler_needs_trace(&mut self, handler: Value) -> bool {
        if self.x.program.all_traced || self.x.program.loading.is_none() {
            return false;
        }
        if !handler.is_func() {
            return true;
        }
        let func = &self.funcs[handler.at()];
        let proto = func.proto;
        if proto >= super::NATIVE {
            return !super::lib::is_frame_blind(Value::func(proto - super::NATIVE));
        }
        if proto >= super::dynamic::LOADED {
            let [unit, number, _] = func.up;
            let super::UserData::Unit(unit, _) = &self.x.users[unit.at()].data else {
                return true;
            };
            return !unit.is_frame_blind(number.i() as usize);
        }
        self.watching(|_, watch| {
            watch
                .functions
                .get(proto as usize)
                .is_none_or(|facts| usize::from(facts.flags) & FRAME_BLIND == 0)
        })
        .unwrap_or(true)
    }

    /// Whether a compiled function must be left: strangers may just have run. `epoch` is the function's own, for as long
    /// as one call of it runs: the count of marks when it was last found sound, which it is until the next mark. Calls
    /// under way, suspended ones too, each find out by themselves that the count went on.
    #[inline(always)]
    pub fn leaves(&mut self, f: u32, epoch: &mut u32) -> bool {
        if *epoch == self.x.marks {
            return false;
        }
        match self.sound_since(f) {
            Some(marks) => {
                *epoch = marks;
                false
            }
            None => true,
        }
    }

    /// The count of marks at which a compiled function is sound, for its next check; None if it must be left.
    #[cold]
    #[inline(never)]
    fn sound_since(&mut self, f: u32) -> Option<u32> {
        let forced = self.x.leave_every != 0;
        if forced {
            self.x.until_left = self.x.until_left.saturating_sub(1);
            if self.x.until_left == 0 {
                self.x.until_left = self.x.leave_every;
                return None;
            }
        }
        (!self.is_unsound(f)).then_some(if forced { ASK_AGAIN } else { self.x.marks })
    }

    /// From here on every so many places where a function might have to be left, it is, as if something had changed. 0:
    /// none.
    pub(super) fn leave_every(&mut self, count: u32) {
        (self.x.leave_every, self.x.until_left) = (count, count);
        if count != 0 {
            self.count_mark();
        }
        self.x.broken = count != 0 && !FUEL;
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

    /// Writes a slotted field in open mode, recording exact insertion order only on `NIL -> non-NIL`.
    #[inline]
    pub fn set_slot(&mut self, t: Value, slot: usize, value: Value) {
        let idx = t.at();
        let place = self.tables[idx].slot_mut(slot);
        let old = *place;
        *place = value;
        if old == NIL && value != NIL {
            self.note_slot_new(idx, t, slot);
        }
    }

    #[inline]
    fn note_slot_new(&mut self, idx: usize, t: Value, slot: usize) {
        let table = &mut self.tables[idx];
        let prefix = table.order_prefix();
        if prefix < 4 || (!prefix.is_power_of_two() && prefix < (super::CUSTOM_ORDER as usize - 1))
        {
            let layout = table.layout as usize;
            if let Some(canonical) = self.x.program.orders.get(layout)
                && canonical.get(prefix) == Some(&(slot as u16))
            {
                table.set_prefix(prefix + 1);
                return;
            }
        }
        Self::note_slot_in(
            table,
            t,
            slot,
            &self.s,
            self.seed,
            &mut self.x,
            &mut self.debt,
        );
    }

    /// Writes a static global in open mode, recording exact insertion order only on `NIL -> non-NIL`.
    #[inline]
    pub fn set_global(&mut self, slot: usize, value: Value) {
        let old = self.s[slot];
        self.s[slot] = value;
        if old == NIL && value != NIL {
            self.note_global(slot);
        }
    }

    fn promote_order(
        table: &mut super::Table,
        idx: usize,
        min_cap: usize,
        large_only: bool,
        seed: super::Seed,
        x: &mut super::Cold,
        debt: &mut isize,
    ) {
        let prefix = table.order_prefix();
        let layout = table.layout as usize;
        let canonical = x.program.orders[layout];
        let init_cap = (x.program.order_caps[layout] as usize).max(min_cap);
        let order = if large_only {
            OrderState::Large(Box::new(TableOrder::from_prefix(
                canonical, prefix, init_cap, seed.0,
            )))
        } else {
            OrderState::from_prefix(canonical, prefix, init_cap, seed.0)
        };
        table.set_custom_order();
        let delta = x.orders.insert(idx, order);
        if delta != 0 {
            x.count_aside_and_check(delta, debt);
        }
    }

    fn slot_live(
        table: &super::Table,
        t: Value,
        slot: usize,
        statics: &[Value],
        first_global: usize,
    ) -> bool {
        let v = match t {
            GLOBALS => statics[first_global + slot],
            _ => table.slot(slot),
        };
        v != NIL
    }

    fn order_key_live(
        table: &super::Table,
        t: Value,
        entry: OrderKey,
        statics: &[Value],
        first_global: usize,
        seed: super::Seed,
    ) -> bool {
        match entry {
            OrderKey::Slot(s) => Self::slot_live(table, t, s as usize, statics, first_global),
            OrderKey::Hash(k) => table.hashed(k, seed) != NIL,
            OrderKey::Dead => false,
        }
    }

    /// Pre-sizes a slotted table's order capacity to match `Table::with_capacity(0, keys)` when a constructor
    /// with more than 4 keyed fields has potentially `nil` values and its class has varying constructor sizes.
    #[cold]
    #[inline(never)]
    pub fn reserve_order(&mut self, t: Value, keys: usize) {
        let idx = t.at();
        let table = &mut self.tables[idx];
        if !table.has_slots() {
            return;
        }
        let target_cap = keys.next_power_of_two().max(4);
        if !table.has_custom_order() {
            Self::promote_order(
                table,
                idx,
                target_cap,
                false,
                self.seed,
                &mut self.x,
                &mut self.debt,
            );
        } else {
            let delta = self
                .x
                .orders
                .with_state_mut(idx, |state, seed| match state {
                    OrderState::Compact(c) if target_cap <= 255 => {
                        c.cap = c.cap.max(target_cap as u8);
                    }
                    _ => {
                        let order = state.ensure_large(seed);
                        order.cap = order.cap.max(target_cap);
                    }
                });
            if delta != 0 {
                self.x.count_aside_and_check(delta, &mut self.debt);
            }
        }
    }

    /// Initializes `GLOBALS`'s custom order right after standard library setup in open mode, removing
    /// duplicate slotted library entries from `GLOBALS.hash` so `pairs(_G)` visits each global once in exact order.
    pub(super) fn init_globals_order(&mut self) {
        let layout = self.tables[GLOBALS.at()].layout;
        let len = self.tables[GLOBALS.at()].hash_len as usize;
        let cap = self.tables[GLOBALS.at()].hash.len();
        let hasher = SeededBuildHasher::new(self.seed.0);
        let mut order = TableOrder {
            entries: Vec::with_capacity(len.max(4)),
            cap,
            slots: ValueMap::with_hasher(hasher),
            hashes: ValueMap::with_hasher(hasher),
        };
        for i in 0..len {
            let key = self.tables[GLOBALS.at()].hash[i].key;
            let entry = if let Some(slot) = self.slot_of(layout, key) {
                self.tables[GLOBALS.at()].hash[i].value = NIL;
                OrderKey::Slot(slot as u32)
            } else {
                OrderKey::Hash(key)
            };
            let pos = order.entries.len();
            order.entries.push(entry);
            order.index_entry(entry, pos);
        }
        self.tables[GLOBALS.at()].set_custom_order();
        let delta = self
            .x
            .orders
            .insert(GLOBALS.at(), OrderState::Large(Box::new(order)));
        if delta != 0 {
            self.x.count_aside_and_check(delta, &mut self.debt);
        }
    }

    #[cold]
    #[inline(never)]
    fn note_global(&mut self, static_slot: usize) {
        let slot = static_slot - self.x.program.first_global;
        let table = &mut self.tables[GLOBALS.at()];
        Self::note_slot_in(
            table,
            GLOBALS,
            slot,
            &self.s,
            self.seed,
            &mut self.x,
            &mut self.debt,
        );
    }

    #[cold]
    #[inline(never)]
    fn note_slot_in(
        table: &mut super::Table,
        t: Value,
        slot: usize,
        statics: &[Value],
        seed: super::Seed,
        x: &mut super::Cold,
        debt: &mut isize,
    ) {
        if !table.has_slots() {
            return;
        }
        let idx = t.at();
        if !table.has_custom_order() {
            let prefix = table.order_prefix();
            let layout = table.layout as usize;
            let canonical = x.program.orders[layout];
            let base_cap = (x.program.order_caps[layout] as usize).max(4);
            if canonical.get(prefix) == Some(&(slot as u16)) {
                if prefix < (super::CUSTOM_ORDER as usize - 1)
                    && !(prefix >= base_cap
                        && prefix.is_power_of_two()
                        && table.has_nil_prefix(canonical, prefix))
                {
                    table.set_prefix(prefix + 1);
                    return;
                }
            } else if canonical[..prefix.min(canonical.len())].contains(&(slot as u16)) {
                return;
            }
            Self::promote_order(table, idx, 0, false, seed, x, debt);
        }
        let first_global = x.program.first_global;
        let delta = x.orders.with_state_mut(idx, |state, order_seed| {
            if let OrderState::Compact(c) = state
                && c.note_slot(slot, |s| {
                    Self::slot_live(table, t, s, statics, first_global)
                })
            {
                return;
            }
            state
                .ensure_large(order_seed)
                .append(OrderKey::Slot(slot as u32), |entry| {
                    Self::order_key_live(table, t, entry, statics, first_global, seed)
                });
        });
        if delta != 0 {
            x.count_aside_and_check(delta, debt);
        }
    }

    /// Records a newly live hash key in an open-mode slotted table's exact order.
    pub(super) fn note_hash_key(&mut self, t: Value, key: Value) {
        let idx = t.at();
        if !self.tables[idx].has_custom_order() {
            Self::promote_order(
                &mut self.tables[idx],
                idx,
                0,
                true,
                self.seed,
                &mut self.x,
                &mut self.debt,
            );
        }
        let (seed, first_global) = (self.seed, self.x.program.first_global);
        let (tables, statics) = (&self.tables, &self.s);
        let delta = self.x.orders.with_large_mut(idx, |order| {
            order.append(OrderKey::Hash(key), |entry| {
                Self::order_key_live(&tables[idx], t, entry, statics, first_global, seed)
            });
        });
        if delta != 0 {
            self.x.count_aside_and_check(delta, &mut self.debt);
        }
    }

    /// Updates a slotted table's order after `Table::append`'s sliding-window queue compaction moved live
    /// array items to the front of `hash` and appended `new_key`.
    pub(super) fn note_array_moved_to_hash(&mut self, t: Value, new_key: Value) {
        let idx = t.at();
        if !self.tables[idx].has_custom_order() {
            Self::promote_order(
                &mut self.tables[idx],
                idx,
                0,
                true,
                self.seed,
                &mut self.x,
                &mut self.debt,
            );
        }
        let hash_entries: Vec<Value> = self.tables[idx]
            .entries()
            .iter()
            .filter(|e| e.value != NIL && e.key != new_key)
            .map(|e| e.key)
            .collect();
        let (seed, first_global) = (self.seed, self.x.program.first_global);
        let (tables, statics) = (&self.tables, &self.s);
        let delta = self.x.orders.with_large_mut(idx, |order| {
            let mut kept: Vec<OrderKey> = hash_entries
                .into_iter()
                .filter(|k| !order.hashes.contains_key(k))
                .map(OrderKey::Hash)
                .collect();
            kept.extend(order.entries.iter().copied().filter(|&entry| {
                Self::order_key_live(&tables[idx], t, entry, statics, first_global, seed)
            }));
            order.cap = luagee_core::table::rehash_hash_capacity(kept.len() + 1, order.cap)
                .expect("table order capacity fits in usize");
            kept.push(OrderKey::Hash(new_key));
            order.slots.clear();
            order.hashes.clear();
            for (pos, &entry) in kept.iter().enumerate() {
                order.index_entry(entry, pos);
            }
            order.entries = kept;
        });
        if delta != 0 {
            self.x.count_aside_and_check(delta, &mut self.debt);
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

    /// Total iteration slots (`arr` + hash/slotted entries) for fuel billing.
    pub(super) fn table_slots(&self, t: Value) -> usize {
        let table = &self.tables[t.at()];
        if !table.has_slots() {
            return table.slots();
        }
        table.arr.len() + self.slotted_entries(t).len()
    }

    /// Resolves a slotted table's non-array order once for traversal.
    fn slotted_entries(&self, t: Value) -> SlottedEntries<'_> {
        let idx = t.at();
        let table = &self.tables[idx];
        let layout = table.layout as usize;
        let names = self.x.program.layouts[layout];
        let globals = (t == GLOBALS).then(|| {
            let first = self.x.program.first_global;
            &self.s[first..first + names.len()]
        });
        let order = if !self.is_watching() {
            SlottedOrder::Layout
        } else if !table.has_custom_order() {
            SlottedOrder::Canonical(&self.x.program.orders[layout][..table.order_prefix()])
        } else {
            match self.x.orders.get(idx) {
                Some(OrderState::Compact(c)) => SlottedOrder::Compact(*c),
                Some(OrderState::Large(o)) => SlottedOrder::Large(o),
                None => SlottedOrder::Empty,
            }
        };
        SlottedEntries {
            table,
            names,
            globals,
            seed: self.seed,
            order,
        }
    }

    /// Lazily scans a slotted table's non-array entries in exact runtime insertion order, counting each visited
    /// entry against `limit` and stopping immediately on the first live entry or when `limit` is exhausted.
    ///
    /// Returns `Some(true)` if a live non-array entry was found, `Some(false)` if every entry was `NIL` (or dead),
    /// or `None` if `limit` was reached before completing the scan.
    pub(super) fn slotted_has_live_entry(
        &self,
        t: Value,
        visited: &mut usize,
        limit: usize,
    ) -> Option<bool> {
        match self.slotted_entries(t).try_for_each_from(0, |_, entry| {
            if *visited == limit {
                return std::ops::ControlFlow::Break(None);
            }
            *visited += 1;
            if entry.is_some_and(|(_, v)| v != NIL) {
                return std::ops::ControlFlow::Break(Some(true));
            }
            std::ops::ControlFlow::Continue(())
        }) {
            std::ops::ControlFlow::Break(res) => res,
            std::ops::ControlFlow::Continue(()) => Some(false),
        }
    }

    /// All non-array entries (slotted and hash) of a slotted table in exact runtime insertion order.
    pub(super) fn ordered_entries(&self, t: Value) -> Vec<(Value, Value)> {
        let table = &self.tables[t.at()];
        if !table.has_slots() {
            return table.entries().iter().map(|e| (e.key, e.value)).collect();
        }
        let entries = self.slotted_entries(t);
        let mut out = Vec::with_capacity(entries.non_dead_len());
        let _ = entries.try_for_each_from::<()>(0, |_, entry| {
            if let Some(kv) = entry {
                out.push(kv);
            }
            std::ops::ControlFlow::Continue(())
        });
        out
    }

    /// The key and value after `key` in a table that has fields in slots: exact insertion order, invalid-key
    /// validation, and skip-slot fuel charges matching [`Vm::next`].
    #[cold]
    pub(super) fn next_slotted(&mut self, t: Value, mut key: Value) -> R<Option<(Value, Value)>> {
        if key.is_num() && key.f() == 0.0 {
            key = Value::int(0);
        }
        let found = {
            let entries = self.slotted_entries(t);
            let items = entries.table.arr.len();
            let total = items + entries.len();
            let from = if key == NIL {
                Some(0)
            } else if key.is_num()
                && let Some(i) = super::num::to_array_index(key.f())
                && i < items
            {
                Some(i + 1)
            } else {
                entries.position_of(self, key).map(|pos| items + pos + 1)
            };
            from.map(|from| {
                if from < items
                    && let Some((k, v, after)) =
                        entries.table.at(from).filter(|found| found.2 <= items)
                {
                    return (Some((k, v)), (after - 1).saturating_sub(from));
                }
                match entries.try_for_each_from(from.saturating_sub(items), |pos, entry| {
                    if let Some((k, v)) = entry
                        && v != NIL
                    {
                        return std::ops::ControlFlow::Break((
                            Some((k, v)),
                            (items + pos).saturating_sub(from),
                        ));
                    }
                    std::ops::ControlFlow::Continue(())
                }) {
                    std::ops::ControlFlow::Break(hit) => hit,
                    std::ops::ControlFlow::Continue(()) => (None, total.saturating_sub(from)),
                }
            })
        };
        let Some((pair, skipped)) = found else {
            self.pay(luagee_core::fuel::ERROR_COST)?;
            return Err(self.error("invalid key to 'next'"));
        };
        self.spend(skipped);
        Ok(pair)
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
            for Variable {
                number: var,
                place,
                at,
            } in &watch.variables
            {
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
        let listed = watch.kinds[kind as usize].functions.of(&watch.numbers);
        let facts = watch.functions.get(func.proto as usize);
        !func.fresh
            && facts.is_some_and(|facts| facts.unsound)
            && listed.binary_search(&(func.proto * 2)).is_ok()
    }

    /// What a table holds in a field of its class.
    fn field_at(&self, t: usize, field: &Field) -> Value {
        let table = &self.tables[t];
        match table.has_slots() && field.slot != u32::MAX {
            true if t == GLOBALS.at() => self.s[self.x.program.first_global + field.slot as usize],
            true => table.slot(field.slot as usize),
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
        for field in watch.fields(class) {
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
            allows: (HAS_NUMBER | BOUNDED) as u32,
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
        // 0 calls 1, which calls 2 and itself, and 2 is read by a list in a list; 3 has nothing to do with them.
        let (functions, mut out) = (4, Writer::default());
        let lists: [&[usize]; 5] = [&[], &[2], &[functions + 1], &[0, 1], &[1]];
        let mut at = 0;
        let lists = lists.map(|list| {
            let mut own = Writer::default();
            own.functions(list);
            let own = own.done().split_off(1);
            out.raw(&own);
            let from = at;
            at += own.len() as u32;
            List {
                at: Range { from, to: at },
                marked: false,
            }
        });
        let function = |callers: u32| FunctionFacts {
            flags: REACHED as u16,
            callers,
            ..FunctionFacts::default()
        };
        let mut watch = Watch {
            facts: out.done().leak(),
            lists: lists.to_vec(),
            places: vec![
                Place::default(),
                Place {
                    needed: 2,
                    ..Place::default()
                },
            ],
            functions: vec![function(0), function(3), function(4), function(0)],
            ..Watch::default()
        };
        assert!(watch.break_place(1));
        let unsound: Vec<bool> = watch.functions.iter().map(|f| f.unsound).collect();
        assert_eq!(unsound, [true, true, true, false]);
        assert!(!watch.break_place(1), "it is broken for good");
    }

    /// A state whose program has two functions, each of which relies on a place of its own.
    fn two_functions() -> Vm {
        let mut out = Writer::default();
        for list in [&[][..], &[0], &[1]] {
            out.functions(list);
        }
        let facts = out.done().leak();
        let place = |needed: u32| Place {
            needed,
            ..Place::default()
        };
        let sound = || FunctionFacts {
            flags: REACHED as u16,
            ..FunctionFacts::default()
        };
        let mut from = Reader::new(facts);
        let lists = [(); 3].map(|()| {
            let count = from.number();
            let begin = (facts.len() - from.left()) as u32;
            from.skip(count);
            let to = begin + count as u32;
            List {
                at: Range { from: begin, to },
                marked: false,
            }
        });
        let mut vm = Vm::new(&crate::rt::EVAL_PROGRAM, 0);
        vm.x.watch = Some(Box::new(Watch {
            facts,
            lists: lists.to_vec(),
            places: vec![Place::default(), place(1), place(2)],
            functions: vec![sound(), sound()],
            ..Watch::default()
        }));
        vm
    }

    fn encode_full_sample_facts(room: Room) -> &'static [u8] {
        let mut out = Writer::default();
        room.write(&mut out);
        // Kind 0: bounded number + 2 listed strings + 2 table classes + 1 function.
        out.number(HAS_NUMBER | BOUNDED | HAS_STRING | LISTED | HAS_TABLE | HAS_FUNCTION);
        out.float(-5.0);
        out.float(10.0);
        out.number(2);
        out.wide(Value::short(b"a").0);
        out.wide(Value::short(b"b").0);
        out.list(&[1, 2]);
        out.list(&[0]);
        // Kind 1: 1 table class + 1 function.
        out.number(HAS_TABLE | HAS_FUNCTION);
        out.list(&[1]);
        out.list(&[2]);
        // 4 interned lists: empty, CALL_ANYONE=[0], THROUGH_ANYONE=[1], nested=[3 + CALL_ANYONE].
        for list in [&[][..], &[0], &[1], &[3 + CALL_ANYONE]] {
            out.functions(list);
        }
        // Class 1 with ITEMS place (1) and FIELD place (2), then end of classes + adoptable.
        for n in [1, ITEMS * 2, 0, 2, FIELD * 2 + 1, 1, 3] {
            out.number(n);
        }
        out.wide(Value::short(b"x").0);
        for n in [0, 0, 0] {
            out.number(n);
        }
        out.list(&[1]);
        // Two captured variables (numbers 2 and 7) with places 3 and 4, then specials.
        for (var, place_list, static_slot) in [(2usize, 1usize, 5usize), (7, 2, 0)] {
            for n in [var + 1, VARIABLE * 2, 0, place_list, static_slot] {
                out.number(n);
            }
        }
        for _ in 0..=SPECIALS {
            out.number(0);
        }
        // 3 functions: 0 unreached, 1 reached with 2 params + vararg + callers list 3, 2 unreached.
        for n in [0, REACHED | VARARG | ENTERED, 1, 2, 0, 0, 1, 4, 1, 3, 0] {
            out.number(n);
        }
        out.done().leak()
    }

    #[test]
    fn room_bytes_matches_watch_size_across_all_encoded_sections() {
        let room = Room {
            kinds: 2,
            texts: 2,
            numbers: 5,
            lists: 4,
            places: 4,
            fields: 1,
            variables: 2,
            functions: 3,
            params: 2,
        };
        static LAYOUTS: &[&[Value]] = &[&[], &[], &[]];
        let encoded = encode_full_sample_facts(room);
        assert_eq!(Watch::room(encoded, LAYOUTS), room.bytes(LAYOUTS.len()));
        let mut watch = Watch::read(encoded, LAYOUTS);
        assert_eq!(watch.size(), room.bytes(LAYOUTS.len()));
        assert!(watch.classes[1].adoptable);
        assert_eq!(watch.fields(1).len(), 1);
        assert_eq!(watch.variable(2), 3);
        assert_eq!(watch.variable(7), 4);
        assert_eq!(watch.variable(5), 0);
        assert!(watch.break_place(1));
        assert!(watch.functions[1].unsound);
        assert!(watch.functions[0].unsound);
        assert!(!watch.functions[2].unsound);
    }

    fn break_place_of(vm: &mut Vm, place: u32) {
        let mut watch = vm.x.watch.take().expect("the facts were read");
        vm.give_up(&mut watch, place, NIL);
        vm.x.watch = Some(watch);
    }

    #[test]
    fn a_function_asks_once_after_a_mark_that_is_not_its_own() {
        let mut vm = two_functions();
        let (mut early, mut late) = (UNMARKED, UNMARKED);
        assert!(!vm.leaves(0, &mut early));
        assert_eq!(early, vm.x.marks, "nothing was marked yet");

        break_place_of(&mut vm, 2);
        assert_ne!(early, vm.x.marks, "it has to ask");
        assert!(!vm.leaves(0, &mut early));
        assert_eq!(early, vm.x.marks, "it need not ask again");
        assert!(vm.leaves(1, &mut late));
        assert!(vm.leaves(1, &mut late), "it is unsound for good");
    }

    #[test]
    fn every_call_under_way_finds_out_by_itself_that_its_function_was_marked() {
        let mut vm = two_functions();
        let (mut outer, mut waiting) = (UNMARKED, UNMARKED);
        break_place_of(&mut vm, 2);
        assert!(!vm.leaves(0, &mut outer));

        break_place_of(&mut vm, 1);
        let mut begun_since = UNMARKED;
        for epoch in [&mut begun_since, &mut outer, &mut waiting] {
            assert!(vm.leaves(0, epoch));
        }
    }

    #[test]
    fn a_function_is_vetted_until_a_mark_or_other_globals_and_only_for_what_fits() {
        let mut vm = two_functions();
        let f = vm.new_func(super::super::Func::new(
            super::super::call::unset,
            super::super::spill,
            0,
        ));
        let mut watch = vm.x.watch.take().expect("the facts were read");
        watch.kinds = vec![Kind {
            allows: HAS_NUMBER as u32,
            low: 0.0,
            high: 9.0,
            ..Kind::default()
        }];
        watch.params = vec![0];
        watch.functions[0].params = Range { from: 0, to: 1 };
        vm.vet(&watch, f);
        vm.x.watch = Some(watch);

        let (fits, other) = ([Value::int(5), TRUE], [Value::int(10)]);
        assert!(vm.is_vetted(f, &fits, true));
        assert!(!vm.is_vetted(f, &other, true));
        assert!(!vm.is_vetted(f, &[], true));

        let env = vm.new_table(0);
        vm.funcs[f.at()].env = env.at() as u32;
        assert!(!vm.is_vetted(f, &fits, false), "it has other globals");
        vm.funcs[f.at()].env = GLOBALS.at() as u32;
        assert!(vm.is_vetted(f, &fits, false));

        vm.x.trace.xpcall_depth = 1;
        assert!(!vm.is_vetted(f, &fits, false), "its calls are asked for");
        vm.x.trace.xpcall_depth = 0;
        break_place_of(&mut vm, 2);
        assert!(!vm.is_vetted(f, &fits, false), "who knows what was marked");
    }

    #[test]
    fn a_function_whose_compiled_code_cannot_wait_is_vetted_only_where_it_need_not() {
        let mut vm = two_functions();
        let mut watch = vm.x.watch.take().expect("the facts were read");
        watch.functions[0].flags |= WAITS as u16;
        let f = vm.new_func(super::super::Func::new(
            super::super::call::unset,
            super::super::spill,
            0,
        ));
        vm.vet(&watch, f);
        vm.x.watch = Some(watch);
        assert!(vm.is_vetted(f, &[], false));
        assert!(!vm.is_vetted(f, &[], true));
    }

    #[test]
    fn a_function_with_other_globals_is_never_vetted() {
        let mut vm = two_functions();
        let watch = vm.x.watch.take().expect("the facts were read");
        let mut func = super::super::Func::new(super::super::call::unset, super::super::spill, 0);
        func.env = vm.new_table(0).at() as u32;
        let f = vm.new_func(func);
        vm.vet(&watch, f);
        vm.x.watch = Some(watch);
        vm.funcs[f.at()].env = GLOBALS.at() as u32;
        assert!(!vm.is_vetted(f, &[], false));
    }

    #[test]
    fn a_kind_allows_anything_only_if_nothing_is_left_out() {
        let all = (BOUNDED - 1) as u32;
        let allows = |allows: u32| {
            let kind = Kind {
                allows,
                ..Kind::default()
            };
            kind.allows_anything()
        };
        assert!(allows(all));
        assert!((0..14).all(|bit| !allows(all & !(1 << bit))));
        assert!(
            [BOUNDED, LISTED, BEGINNING]
                .iter()
                .all(|limit| !allows(all | *limit as u32))
        );
    }

    #[test]
    fn places_to_leave_at_are_counted_though_nothing_was_marked() {
        let mut vm = two_functions();
        vm.leave_every(3);
        let mut epoch = UNMARKED;
        let left: Vec<bool> = (0..7).map(|_| vm.leaves(0, &mut epoch)).collect();
        assert_eq!(left, [false, false, true, false, false, true, false]);
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic]
    fn inflated_room_count_is_caught_on_decode() {
        let mut room = Room {
            kinds: 2,
            texts: 2,
            numbers: 5,
            lists: 4,
            places: 4,
            fields: 1,
            variables: 2,
            functions: 3,
            params: 2,
        };
        room.params += 1;
        static LAYOUTS: &[&[Value]] = &[&[], &[], &[]];
        let encoded = encode_full_sample_facts(room);
        let _ = Watch::read(encoded, LAYOUTS);
    }

    #[test]
    fn seeded_order_hasher_distributes_number_keys_uniformly_and_varies_with_seed() {
        use std::hash::BuildHasher;

        const N: usize = 16_384;
        const MASK: usize = N - 1;
        let hash_one =
            |seed: u64, value: Value| -> u64 { SeededBuildHasher::new(seed).hash_one(value) };

        let sets: [(&str, Vec<Value>); 3] = [
            (
                "negative",
                (1..=N).map(|i| Value::num(-(i as f64))).collect(),
            ),
            (
                "sparse_large",
                (1..=N)
                    .map(|i| Value::num((1_000_000 + i * 7) as f64))
                    .collect(),
            ),
            (
                "fractional",
                (1..=N).map(|i| Value::num(i as f64 + 0.125)).collect(),
            ),
        ];

        let (seed_a, seed_b) = (0x1234_5678_9abc_def0u64, 0xfedc_ba98_7654_3210u64);
        for (name, keys) in sets {
            let mut buckets = vec![0usize; N];
            let mut h2_tags = [false; 128];
            let mut same_bucket = 0usize;
            for &key in &keys {
                let ha = hash_one(seed_a, key);
                let hb = hash_one(seed_b, key);
                let ba = (ha as usize) & MASK;
                let bb = (hb as usize) & MASK;
                buckets[ba] += 1;
                h2_tags[(ha >> 57) as usize] = true;
                if ba == bb {
                    same_bucket += 1;
                }
            }
            let max_bucket = buckets.into_iter().max().unwrap_or(0);
            let distinct_h2 = h2_tags.into_iter().filter(|&seen| seen).count();
            assert!(
                max_bucket <= 24,
                "{name}: bucket collision spike ({max_bucket} keys in one bucket)"
            );
            assert!(
                distinct_h2 >= 100,
                "{name}: top-7 SwissTable h2 tag collapse ({distinct_h2}/128 distinct)"
            );
            assert!(
                same_bucket < N / 16,
                "{name}: different seeds produced too many shared buckets ({same_bucket}/{N})"
            );
        }
    }

    #[test]
    fn orders_accounting_tracks_compact_large_maps_and_shrinks() {
        let mut orders = Orders::new(42);
        let mut tracked = 0isize;
        assert_eq!(orders.size(), 0);

        for i in 1..=256usize {
            let compact = OrderState::from_prefix(&[0, 1], 2, 4, 42);
            tracked += orders.insert(i, compact);
        }
        assert_eq!(tracked as usize, orders.size());
        assert!(
            orders.size() >= 256 * ORDER_MAP_ENTRY_BYTES,
            "compact orders must account for Orders::map capacity, got {}",
            orders.size()
        );

        let before_large = orders.size();
        tracked += orders.with_large_mut(1, |order| {
            for k in 1..=64 {
                let key = Value::num(-(k as f64));
                let pos = order.entries.len();
                order.entries.push(OrderKey::Hash(key));
                order.hashes.insert(key, pos);
            }
        });
        assert_eq!(tracked as usize, orders.size());
        assert!(
            orders.size()
                >= before_large
                    + TABLE_ORDER_BOX_BYTES
                    + 64 * (ORDER_KEY_BYTES + HASH_MAP_ENTRY_BYTES),
            "large order must account for Box, entries, and hash maps (before={before_large}, after={})",
            orders.size()
        );

        for i in 1..=256usize {
            tracked += orders.remove(i);
        }
        assert_eq!(tracked as usize, orders.size());
        orders.shrink();
        assert_eq!(
            orders.size(),
            0,
            "shrinking empty Orders must release map capacity"
        );
    }

    #[test]
    fn tracked_map_counts_exact_buckets_across_growth_removals_and_shrink() {
        let mut map: IndexMap<OrderState> = IndexMap::with_hasher(IndexBuildHasher::new(7));
        assert_eq!(map.bytes(ORDER_MAP_ENTRY_BYTES), 0);

        // Fresh full-sized map: exact power-of-two bucket allocation, never 2x overcounted.
        // 14 entries -> full_cap = 14 -> 16 buckets (not 32).
        for i in 0..14usize {
            map.insert(i, OrderState::from_prefix(&[0, 1], 2, 4, 7));
        }
        assert_eq!(map.full_cap, 14);
        assert_eq!(
            map.bytes(ORDER_MAP_ENTRY_BYTES),
            16 * (ORDER_MAP_ENTRY_BYTES + 1) + 16
        );

        // Removing a few entries and calling shrink_to_fit when len still needs 16 buckets must not drop full_cap.
        for i in 0..4usize {
            map.remove(&i);
        }
        map.shrink_to_fit();
        assert_eq!(map.full_cap, 14);
        assert_eq!(
            map.bytes(ORDER_MAP_ENTRY_BYTES),
            16 * (ORDER_MAP_ENTRY_BYTES + 1) + 16
        );

        // Grow to 1,000 entries -> full_cap = 1792 -> 2048 buckets (exact, not 4096).
        for i in 0..4usize {
            map.insert(i, OrderState::from_prefix(&[0, 1], 2, 4, 7));
        }
        for i in 14..1_000usize {
            map.insert(i, OrderState::from_prefix(&[0, 1], 2, 4, 7));
        }
        let peak_full = map.full_cap;
        let peak_buckets = (peak_full / 7) * 8;
        assert!(peak_buckets.is_power_of_two());
        let peak_bytes = peak_buckets * (ORDER_MAP_ENTRY_BYTES + 1) + 16;
        assert_eq!(map.bytes(ORDER_MAP_ENTRY_BYTES), peak_bytes);

        // Removing 80% of entries leaves tombstones without freeing buckets: counted bytes must not drop.
        for i in 0..800usize {
            map.remove(&i);
        }
        assert_eq!(
            map.bytes(ORDER_MAP_ENTRY_BYTES),
            peak_bytes,
            "mass removals must not undercount still-allocated bucket storage"
        );

        // `shrink_to_fit` reallocates down to live entries and updates `full_cap`.
        map.shrink_to_fit();
        assert!(
            map.bytes(ORDER_MAP_ENTRY_BYTES) < peak_bytes / 2,
            "shrink_to_fit must lower counted bucket storage after mass removals"
        );
        let shrunk_buckets = if map.full_cap < 8 {
            map.full_cap + 1
        } else {
            (map.full_cap / 7) * 8
        };
        assert_eq!(
            map.bytes(ORDER_MAP_ENTRY_BYTES),
            shrunk_buckets * (ORDER_MAP_ENTRY_BYTES + 1) + 16
        );

        // Clearing and resetting releases all storage back to zero.
        map.clear();
        assert!(map.is_empty());
        assert_eq!(
            map.bytes(ORDER_MAP_ENTRY_BYTES),
            shrunk_buckets * (ORDER_MAP_ENTRY_BYTES + 1) + 16
        );
        map.reset(IndexBuildHasher::new(7));
        assert_eq!(map.bytes(ORDER_MAP_ENTRY_BYTES), 0);
    }

    /// Class 1 may have a metatable of class 1 or none, and booleans `true` for items.
    fn one_class() -> (Vm, Watch) {
        static PROGRAM: crate::rt::Program = crate::rt::Program {
            layouts: &[&[], &[]],
            ..crate::rt::empty_program(false)
        };
        let kind = |allows: usize| Kind {
            allows: allows as u32,
            tables: Range { from: 0, to: 1 },
            ..Kind::default()
        };
        let place = |kind: u32| Place {
            kind,
            ..Place::default()
        };
        let mut class = ClassFacts {
            adoptable: true,
            ..ClassFacts::default()
        };
        (class.own[META], class.own[ITEMS]) = (1, 2);
        let watch = Watch {
            kinds: vec![kind(HAS_TABLE | HAS_NIL), kind(HAS_TRUE)],
            numbers: vec![1],
            places: vec![Place::default(), place(0), place(1)],
            classes: vec![ClassFacts::default(), class],
            ..Watch::default()
        };
        (Vm::new(&PROGRAM, 0), watch)
    }

    #[test]
    fn tables_looked_at_in_vain_use_up_the_room_for_that_with_their_metatables() {
        let (mut vm, mut watch) = one_class();
        let mut items = vec![TRUE; 1000];
        items[999] = FALSE;
        let (table, meta) = (vm.new_table(0), vm.table_of(&items));
        vm.tables[table.at()].meta = meta.at() as u32;

        assert!(!vm.try_adopt_table(&mut watch, 0, table));
        assert_eq!(watch.refused, 1000);
        watch.refused = REFUSALS - 1500;
        for left in [500, 500] {
            assert!(!vm.try_adopt_table(&mut watch, 0, table));
            assert_eq!(REFUSALS - watch.refused, left);
        }
    }

    #[test]
    fn refused_empty_tables_also_charge_watched_fields() {
        let (mut vm, mut watch) = one_class();
        let key = vm.str(b"required");
        watch.fields = vec![Field {
            name: key,
            place: 2,
            slot: u32::MAX,
        }];
        watch.classes[1].fields = Range { from: 0, to: 1 };
        let table = vm.new_table(0);
        assert!(!vm.try_adopt_table(&mut watch, 0, table));
        assert_eq!(watch.refused, 1);
    }

    #[test]
    fn a_table_that_fits_is_adopted_with_its_metatable_and_uses_up_nothing() {
        let (mut vm, mut watch) = one_class();
        let (table, meta) = (vm.table_of(&[TRUE; 10]), vm.table_of(&[TRUE; 20]));
        vm.tables[table.at()].meta = meta.at() as u32;

        assert!(vm.try_adopt_table(&mut watch, 0, table));
        assert_eq!(watch.refused, 0);
        let layouts = [table, meta].map(|t| class_of(vm.tables[t.at()].layout));
        assert_eq!(layouts, [1, 1]);
    }

    #[test]
    fn a_long_chain_of_metatables_is_refused_without_following_it() {
        let (mut vm, mut watch) = one_class();
        let mut table = vm.new_table(0);
        for _ in 0..200_000 {
            let next = vm.new_table(0);
            vm.tables[next.at()].meta = table.at() as u32;
            table = next;
        }
        assert!(!vm.try_adopt_table(&mut watch, 0, table));
        assert_eq!(vm.tables[table.at()].layout, 0);
    }
}
