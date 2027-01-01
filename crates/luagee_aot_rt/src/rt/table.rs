//! Lua tables: values for the keys 1..n, an insertion-ordered hash part, and slots for the fields the compiler placed.
//!
//! The array and hash parts follow the interpreter's policies (growth, compaction, the border `#` finds), because
//! `pairs` shows them: the same program visits the same keys in the same order. A table whose keys the program lists
//! has no slots; its constant fields are hash entries found through a predicted position.

use std::cell::Cell;

use super::memory::bytes_of;
use super::num;
use super::value::{NIL, Value};

/// Fields kept inside the table object; a layout's further fields are in `more`.
pub const SLOTS: usize = 7;

/// The flag of a metatable `newproxy(true)` made.
pub const PROXY: u8 = 1;
/// The flag of a table that may have a number above zero among its hash entries: a key that can come to follow its items.
const NUMBERED: u8 = 2;
/// The flag of a table whose length and order show nowhere: its array part may have gaps where the interpreter's ends.
pub const LOOSE: u8 = 4;
/// Shift for the 5-bit insertion-order state packed into `Table::flags` (`0..=30` canonical slot prefix, `31` custom).
pub const ORDER_SHIFT: u8 = 3;
/// Sentinel value in `Table::flags >> ORDER_SHIFT` indicating per-table order tracking in `Cold::orders`.
pub const CUSTOM_ORDER: u8 = 31;

/// The longest gap such a table fills with nils, and the first place it can begin at.
const GAP: usize = 3;
const START: usize = 16;

#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub key: Value,
    pub value: Value,
    /// The first entry of the chain of the bucket at this position, plus one.
    head: u32,
    /// The next entry of this entry's chain, plus one.
    next: u32,
}

const EMPTY: Entry = Entry {
    key: NIL,
    value: NIL,
    head: 0,
    next: 0,
};

/// Storage that dead and grown tables gave back, by the power of two it holds. The system would take it page by page
/// and clear new pages for the next table; a collection gives it what no table took since the one before.
#[derive(Default)]
pub struct Spare {
    /// The entries moved since the last look, for the fuel they cost.
    moved: usize,
    /// How many bytes more a table that grows may take.
    pub(super) room: isize,
    /// The bytes of all that is here.
    bytes: isize,
    arrays: [Vec<Vec<Value>>; CLASSES],
    hashes: [Vec<Box<[Entry]>>; CLASSES],
    /// By their number.
    fields: Vec<Vec<Box<[Value]>>>,
}

/// Longer storage the system moves by itself, without a copy.
const CLASSES: usize = 16;

impl Spare {
    pub fn take_moved(&mut self) -> usize {
        std::mem::take(&mut self.moved)
    }

    pub(super) fn bytes(&self) -> isize {
        self.bytes
    }

    /// Whether a table may take so many places more of a size.
    pub(super) fn allows<T>(&self, places: usize) -> bool {
        let bytes = places.checked_mul(size_of::<T>());
        let bytes = bytes.and_then(|bytes| isize::try_from(bytes).ok());
        bytes.is_some_and(|bytes| bytes <= self.room)
    }

    /// Gives an array room for `capacity` values; false when that is more than there may be.
    fn grow(&mut self, arr: &mut Vec<Value>, capacity: usize) -> bool {
        if !self.allows::<Value>(capacity - arr.capacity()) {
            return false;
        }
        match self
            .arrays
            .get_mut(capacity.ilog2() as usize)
            .and_then(Vec::pop)
        {
            Some(mut longer) => {
                self.bytes -= bytes_of_array(&longer);
                longer.extend_from_slice(arr);
                self.keep_array(std::mem::replace(arr, longer));
            }
            None => arr.reserve_exact(capacity - arr.len()),
        }
        true
    }

    /// A hash part with room for so many keys.
    pub fn hash(&mut self, keys: usize) -> Box<[Entry]> {
        if keys == 0 {
            return Box::default();
        }
        let capacity = keys.next_power_of_two().max(4);
        match self
            .hashes
            .get_mut(capacity.ilog2() as usize)
            .and_then(Vec::pop)
        {
            Some(mut hash) => {
                self.bytes -= bytes_of(&hash);
                hash.fill(EMPTY);
                hash
            }
            None => vec![EMPTY; capacity].into(),
        }
    }

    /// A table's fields beyond those inside it, all nil.
    pub fn fields(&mut self, count: usize) -> Box<[Value]> {
        match self.fields.get_mut(count).and_then(Vec::pop) {
            Some(mut fields) => {
                self.bytes -= bytes_of(&fields);
                fields.fill(NIL);
                fields
            }
            None => vec![NIL; count].into(),
        }
    }

    pub fn keep_fields(&mut self, fields: Box<[Value]>) {
        let count = fields.len();
        if self.fields.len() <= count {
            self.fields.resize_with(count + 1, Vec::new);
        }
        self.bytes += bytes_of(&fields);
        self.fields[count].push(fields);
    }

    pub fn keep_array(&mut self, mut arr: Vec<Value>) {
        let capacity = arr.capacity();
        if capacity.is_power_of_two() && (capacity.ilog2() as usize) < CLASSES {
            arr.clear();
            self.bytes += bytes_of_array(&arr);
            self.arrays[capacity.ilog2() as usize].push(arr);
        }
    }

    pub fn keep_hash(&mut self, hash: Box<[Entry]>) {
        if !hash.is_empty() && (hash.len().ilog2() as usize) < CLASSES {
            self.bytes += bytes_of(&hash);
            self.hashes[hash.len().ilog2() as usize].push(hash);
        }
    }
}

fn bytes_of_array(arr: &Vec<Value>) -> isize {
    (arr.capacity() * size_of::<Value>()) as isize
}

/// The key of the table hash. No result depends on it: it only decides which entries share a chain.
#[derive(Clone, Copy, Debug)]
pub struct Seed(pub u64);

impl Seed {
    #[inline(always)]
    pub fn hash(self, key: Value) -> u32 {
        let product = u128::from(key.0 ^ self.0) * 0x9e37_79b9_7f4a_7c15;
        ((product >> 64) as u64 ^ product as u64) as u32
    }
}

#[derive(Debug)]
pub struct Table {
    /// The values of the keys 1..=len; a nil inside is a hole.
    pub arr: Vec<Value>,
    /// `hash_len` entries in insertion order (a nil value keeps its place for `next`), then free ones; none, or a
    /// power of two.
    pub hash: Box<[Entry]>,
    pub more: Box<[Value]>,
    pub hash_len: u32,
    /// The metatable's index; 0 is none.
    pub meta: u32,
    /// Which keys the slots hold; 0 is none, and so is a number with [`PLAIN`](super::PLAIN) in it.
    pub layout: u32,
    /// Metamethods this table is known to lack as a metatable: forgotten by any write of a hash entry.
    pub absent: Cell<u16>,
    pub mark: u8,
    /// [`PROXY`] and [`NUMBERED`].
    pub flags: u8,
    pub slots: [Value; SLOTS],
}

impl Table {
    pub fn new(layout: u32) -> Table {
        Table {
            arr: Vec::new(),
            hash: Box::default(),
            more: Box::default(),
            hash_len: 0,
            meta: 0,
            layout,
            absent: Cell::new(0),
            mark: 0,
            flags: 0,
            slots: [NIL; SLOTS],
        }
    }

    /// The bytes of what it holds outside itself.
    #[inline(always)]
    pub fn storage(&self) -> isize {
        bytes_of_array(&self.arr) + bytes_of(&self.more) + bytes_of(&self.hash)
    }

    /// Whether some of its fields are in slots.
    #[inline(always)]
    pub fn has_slots(&self) -> bool {
        self.layout as i32 > 0
    }

    /// Length of the canonical slot insertion-order prefix (`0..=30`), or `CUSTOM_ORDER` (`31`) if tracked in `Cold::orders`.
    #[inline(always)]
    pub fn order_prefix(&self) -> usize {
        (self.flags >> ORDER_SHIFT) as usize
    }

    /// Whether this slotted table's exact key order lives in `Cold::orders`.
    #[inline(always)]
    pub fn has_custom_order(&self) -> bool {
        (self.flags >> ORDER_SHIFT) == CUSTOM_ORDER
    }

    /// Records that slots `0..prefix` were inserted in canonical order with no hash keys interleaved.
    #[inline(always)]
    pub fn set_prefix(&mut self, prefix: usize) {
        debug_assert!(prefix < CUSTOM_ORDER as usize);
        self.flags = (self.flags & 7) | ((prefix as u8) << ORDER_SHIFT);
    }

    /// Marks that this slotted table's exact key order is tracked in `Cold::orders`.
    #[inline(always)]
    pub fn set_custom_order(&mut self) {
        self.flags = (self.flags & 7) | (CUSTOM_ORDER << ORDER_SHIFT);
    }

    /// Whether any slot in the canonical prefix `order[0..prefix]` currently holds `NIL` (a tombstone).
    #[inline]
    pub fn has_nil_prefix(&self, order: &[u16], prefix: usize) -> bool {
        order[..prefix]
            .iter()
            .any(|&s| self.slot(s as usize) == NIL)
    }

    /// How many places iteration goes through.
    pub fn slots(&self) -> usize {
        self.arr.len() + self.hash_len as usize
    }

    pub fn entries(&self) -> &[Entry] {
        &self.hash[..self.hash_len as usize]
    }

    /// Whether a hash entry may come to follow the items.
    #[inline(always)]
    pub fn is_numbered(&self) -> bool {
        self.flags & NUMBERED != 0
    }

    /// Whether the array part, `len` long, can go on at a place that is not the next.
    #[inline]
    pub fn spans(&self, at: usize, len: usize) -> bool {
        let gap = if len == 0 { START } else { GAP };
        self.flags & (LOOSE | NUMBERED) == LOOSE && at.checked_sub(len).is_some_and(|n| n <= gap)
    }

    /// The entry of a key and its position. Nothing on the way of a read can fail: so the compiler of the generated code
    /// sees that a read changes nothing, and what was read before it need not be read again.
    #[inline(always)]
    fn entry(&self, key: Value, hash: u32) -> Option<(usize, &Entry)> {
        let mut at = self
            .hash
            .get(hash as usize & self.hash.len().wrapping_sub(1))?
            .head as usize;
        while let Some(entry) = self.hash.get(at.wrapping_sub(1)) {
            if entry.key == key {
                return Some((at - 1, entry));
            }
            at = entry.next as usize;
        }
        None
    }

    #[inline]
    pub fn find(&self, key: Value, seed: Seed) -> Option<usize> {
        self.entry(key, seed.hash(key)).map(|(at, _)| at)
    }

    /// The value of a canonical key that is neither a number nor in a slot, and its place among the hash entries if it is there.
    #[inline(always)]
    pub fn entry_of(&self, key: Value, seed: Seed) -> (Value, usize) {
        self.entry(key, seed.hash(key))
            .map_or((NIL, usize::MAX), |(at, entry)| (entry.value, at))
    }

    /// The hash value of a key already canonical (no negative zero, long strings interned).
    #[inline]
    pub fn hashed(&self, key: Value, seed: Seed) -> Value {
        self.entry(key, seed.hash(key))
            .map_or(NIL, |(_, entry)| entry.value)
    }

    #[inline(always)]
    pub fn get_int(&self, i: i64, seed: Seed) -> Value {
        match self.arr.get(num::place(i)) {
            Some(value) => *value,
            None => self.get_int_far(i, seed),
        }
    }

    #[cold]
    #[inline(never)]
    pub fn get_int_far(&self, i: i64, seed: Seed) -> Value {
        if self.hash_len == 0 || (i > 0 && !self.is_numbered()) {
            return NIL;
        }
        self.hashed(Value::int(i), seed)
    }

    #[inline(always)]
    pub fn get(&self, key: Value, seed: Seed) -> Value {
        if key.is_num() {
            return self.get_num(key.f(), seed);
        }
        self.hashed(key, seed)
    }

    #[inline(always)]
    pub fn get_num(&self, n: f64, seed: Seed) -> Value {
        let i = num::int(n);
        if i as f64 == n {
            return self.get_int(i, seed);
        }
        self.hashed(Value::num(n), seed)
    }

    /// `t[i] = value` where that writes over an item, or adds one the array part has room for.
    #[inline(always)]
    pub fn set_item(&mut self, i: i64, value: Value) -> bool {
        let at = num::place(i);
        if let Some(slot) = self.arr.get_mut(at) {
            *slot = value;
            return true;
        }
        let is_next = at == self.arr.len() && at < self.arr.capacity();
        let adds = is_next && !self.is_numbered() && value != NIL && !is_queue(&self.arr);
        if adds {
            self.arr.push(value);
        }
        adds
    }

    /// Updates an already-live hash entry or writes `NIL` without changing insertion order.
    /// Returns `false` only when `value != NIL` and `key` was absent or a `NIL` tombstone in `hash`.
    #[inline(always)]
    pub(super) fn update_live_or_nil(&mut self, key: Value, value: Value, hash: u32) -> bool {
        self.absent.set(0);
        let bucket = hash as usize & self.hash.len().wrapping_sub(1);
        let mut at = self.hash.get(bucket).map_or(0, |first| first.head) as usize;
        while let Some(entry) = self.hash.get_mut(at.wrapping_sub(1)) {
            if entry.key == key {
                let was_live = entry.value != NIL;
                entry.value = value;
                return was_live || value == NIL;
            }
            at = entry.next as usize;
        }
        value == NIL
    }

    /// Writes a hash entry; false when there is no room for one more.
    #[inline(always)]
    pub(super) fn insert(&mut self, key: Value, value: Value, hash: u32) -> bool {
        self.absent.set(0);
        let bucket = hash as usize & self.hash.len().wrapping_sub(1);
        let mut at = self.hash.get(bucket).map_or(0, |first| first.head) as usize;
        while let Some(entry) = self.hash.get_mut(at.wrapping_sub(1)) {
            if entry.key == key {
                entry.value = value;
                return true;
            }
            at = entry.next as usize;
        }
        let fits = (self.hash_len as usize) < self.hash.len();
        if fits && value != NIL {
            self.push_entry(key, value, hash);
        }
        fits || value == NIL
    }

    #[inline(always)]
    pub(super) fn push_entry(&mut self, key: Value, value: Value, hash: u32) {
        if key.is_num() && key.f() > 0.0 {
            self.flags |= NUMBERED;
        }
        let at = self.hash_len as usize;
        let bucket = hash as usize & (self.hash.len() - 1);
        let next = std::mem::replace(&mut self.hash[bucket].head, at as u32 + 1);
        let entry = &mut self.hash[at];
        (entry.key, entry.value, entry.next) = (key, value, next);
        self.hash_len += 1;
    }

    /// Drops the entries set to nil and makes room for one more key after `front` new ones placed before the rest. False
    /// when that takes more than there may be: nothing is changed.
    #[inline(never)]
    #[must_use]
    pub(super) fn rehash(&mut self, front: usize, seed: Seed, spare: &mut Spare) -> bool {
        let live = self.entries().iter().filter(|e| e.value != NIL).count();
        let Some(needed) = live.checked_add(front).and_then(|n| n.checked_add(1)) else {
            return false;
        };
        let Some(capacity) = luagee_core::table::rehash_hash_capacity(needed, self.hash.len())
        else {
            return false;
        };
        if !spare.allows::<Entry>(capacity - self.hash.len()) {
            return false;
        }
        self.flags &= !NUMBERED;
        let old = std::mem::replace(&mut self.hash, spare.hash(capacity));
        let old_len = std::mem::take(&mut self.hash_len) as usize;
        spare.moved += old_len + front;
        if front > 0 {
            for i in 0..self.arr.len() {
                if self.arr[i] != NIL {
                    let key = Value::int(i as i64 + 1);
                    self.push_entry(key, self.arr[i], seed.hash(key));
                }
            }
        }
        for entry in old[..old_len].iter().filter(|e| e.value != NIL) {
            self.push_entry(entry.key, entry.value, seed.hash(entry.key));
        }
        spare.keep_hash(old);
        true
    }

    /// Makes a place the next one of the array part, with nils before it. False when there may be no room for them.
    #[must_use]
    pub(super) fn bridge(&mut self, at: usize, spare: &mut Spare) -> bool {
        if at > self.arr.capacity() && !spare.grow(&mut self.arr, at.next_power_of_two().max(4)) {
            return false;
        }
        self.arr.resize(at, NIL);
        true
    }

    /// Adds the value of the key after the array part, and moves the keys that then follow it out of the hash part. False
    /// when that takes more than there may be: nothing is changed.
    #[cold]
    #[must_use]
    pub(super) fn append(&mut self, value: Value, seed: Seed, spare: &mut Spare) -> bool {
        let len = self.arr.len();
        // A window sliding up (a queue) leaves nils in front: its live values move to the hash part.
        if is_queue(&self.arr) {
            let live = self.arr.iter().filter(|v| **v != NIL).count();
            if live * 2 <= len {
                if !self.rehash(live, seed, spare) {
                    return false;
                }
                self.absent.set(0);
                self.arr.clear();
                let key = Value::int(len as i64 + 1);
                self.push_entry(key, value, seed.hash(key));
                return true;
            }
        }
        let mut following = 0;
        if self.is_numbered() {
            while self.hashed(Value::int((len + 2 + following) as i64), seed) != NIL {
                following += 1;
            }
        }
        let required = len + 1 + following;
        if required > self.arr.capacity() {
            let capacity = (self.arr.capacity() * 2)
                .max(required.next_power_of_two())
                .max(4);
            if !spare.grow(&mut self.arr, capacity) {
                return false;
            }
        }
        self.arr.push(value);
        for _ in 0..following {
            let key = Value::int(self.arr.len() as i64 + 1);
            let at = self.find(key, seed).expect("a key just counted");
            self.arr
                .push(std::mem::replace(&mut self.hash[at].value, NIL));
        }
        true
    }

    /// The length operator: a border, found the same way every time.
    #[inline(always)]
    pub fn border(&self) -> i64 {
        match self.arr.last() {
            Some(&NIL) => border(&self.arr),
            _ => self.arr.len() as i64,
        }
    }

    /// The position after `key` in the order of iteration, for [`Table::at`]; None when the table has no such key.
    pub fn position(&self, mut key: Value, seed: Seed) -> Option<usize> {
        if key == NIL {
            return Some(0);
        }
        if key.is_num() {
            let n = key.f();
            if let Some(i) = num::to_array_index(n)
                && i < self.arr.len()
            {
                return Some(i + 1);
            }
            if n == 0.0 {
                key = Value::int(0);
            }
        }
        self.find(key, seed).map(|at| self.arr.len() + at + 1)
    }

    /// The first live key at or after a position: its key, value, and the position after it.
    #[inline(always)]
    pub fn at(&self, mut position: usize) -> Option<(Value, Value, usize)> {
        let len = self.arr.len();
        while position < len {
            let value = self.arr[position];
            position += 1;
            if value != NIL {
                return Some((Value::int(position as i64), value, position));
            }
        }
        while let Some(entry) = self.entries().get(position - len) {
            position += 1;
            if entry.value != NIL {
                return Some((entry.key, entry.value, position));
            }
        }
        None
    }

    /// `table.clear`: every value set to nil.
    pub fn clear(&mut self) {
        self.arr.fill(NIL);
        let len = self.hash_len as usize;
        self.hash[..len].iter_mut().for_each(|e| e.value = NIL);
        self.slots = [NIL; SLOTS];
        self.more.fill(NIL);
        self.absent.set(0);
    }

    /// The live values of the array part up to its last, and the count of live hash entries.
    pub fn shape(&self) -> (usize, usize) {
        let end = self
            .arr
            .iter()
            .rposition(|v| *v != NIL)
            .map_or(0, |i| i + 1);
        (
            end,
            self.entries().iter().filter(|e| e.value != NIL).count(),
        )
    }

    /// The slot `k` of a layout: nil when the table has no room for it.
    #[inline(always)]
    pub fn slot(&self, k: usize) -> Value {
        let more = || self.more.get(k - SLOTS);
        *self.slots.get(k).or_else(more).unwrap_or(&NIL)
    }

    #[inline(always)]
    pub fn slot_mut(&mut self, k: usize) -> &mut Value {
        if k < SLOTS {
            &mut self.slots[k]
        } else {
            &mut self.more[k - SLOTS]
        }
    }

    /// A field kept as a hash entry, looked for at the position its constructor gives it first.
    #[inline(always)]
    pub fn field(&self, key: Value, hint: usize, seed: Seed) -> Value {
        match self.hash.get(hint) {
            Some(entry) if entry.key == key => entry.value,
            _ => self.hashed(key, seed),
        }
    }
}

/// Whether the items may be a queue, which has to be looked at before it grows ([`Table::append`]).
#[inline]
pub(super) fn is_queue(items: &[Value]) -> bool {
    luagee_core::table::may_be_queue(items.len()) && items[0] == NIL
}

/// The border `#` finds among the items of a table.
#[cold]
#[inline(never)]
pub(super) fn border(items: &[Value]) -> i64 {
    let (mut low, mut high) = (0, items.len());
    if items.last().is_some_and(|last| *last != NIL) {
        return high as i64;
    }
    while high - low > 1 {
        // No array is so long that this overflows.
        let middle = (low + high) / 2;
        match items.get(middle - 1) {
            Some(&NIL) => high = middle,
            _ => low = middle,
        }
    }
    low as i64
}
