//! Lua tables: an array part for the keys 1..n and a hash part that iterates in the order keys first arrived.
//!
//! Iteration never depends on an address or a hash: `next` walks the array part, then the hash part's entries in
//! insertion order. Assigning `nil` leaves the entry in place (so `next` keeps working while a loop clears fields);
//! the entries are compacted when the hash part grows.

use std::cell::Cell;

use crate::heap::KeyHasher;
use crate::value::{LocalHandle, SLOT_BYTES, SlotVal};
use crate::{Limit, LuaError};

pub(crate) type WriteBudget<'a> = dyn FnMut(u64, usize) -> Result<(), LuaError> + 'a;

#[cfg(test)]
mod tests;

/// Bit positions in `Table::tmcache` for the 16 Lua metamethods.
pub(crate) const TM_INDEX: u8 = 0;
pub(crate) const TM_NEWINDEX: u8 = 1;
pub(crate) const TM_CALL: u8 = 2;
pub(crate) const TM_ADD: u8 = 3;
pub(crate) const TM_SUB: u8 = 4;
pub(crate) const TM_MUL: u8 = 5;
pub(crate) const TM_DIV: u8 = 6;
pub(crate) const TM_MOD: u8 = 7;
pub(crate) const TM_POW: u8 = 8;
pub(crate) const TM_UNM: u8 = 9;
pub(crate) const TM_CONCAT: u8 = 10;
pub(crate) const TM_LEN: u8 = 11;
pub(crate) const TM_EQ: u8 = 12;
pub(crate) const TM_LT: u8 = 13;
pub(crate) const TM_LE: u8 = 14;
pub(crate) const TM_TOSTRING: u8 = 15;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    pub(crate) key: SlotVal,
    pub(crate) value: SlotVal,
    /// Low 32 bits of the keyed SipHash-1-3 hash of `key`.
    pub(crate) hash: u32,
    /// 1-based head entry index for hash bucket == this slot's index (`0` = empty bucket).
    pub(crate) head: u32,
    /// 1-based next entry index in this entry's hash bucket chain (`0` = end of chain).
    pub(crate) next: u32,
}

impl Entry {
    pub(crate) const EMPTY: Entry = Entry {
        key: SlotVal::Nil,
        value: SlotVal::Nil,
        hash: 0,
        head: 0,
        next: 0,
    };
}

pub(crate) const ENTRY_BYTES: usize = 48;
const _: () = assert!(std::mem::size_of::<Entry>() == ENTRY_BYTES);

/// How a table's keys and values are treated by the collector, parsed from its metatable's `__mode` field.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WeakMode {
    /// Both keys and values are strong references.
    #[default]
    Strong,
    /// Weak keys, strong values (ephemeron table: `__mode` contains `'k'` only).
    Keys,
    /// Strong keys, weak values (`__mode` contains `'v'` only).
    Values,
    /// Both keys and values are weak (`__mode` contains both `'k'` and `'v'`).
    Both,
}

impl WeakMode {
    #[inline]
    pub(crate) fn from_bytes(bytes: &[u8]) -> WeakMode {
        let k = bytes.contains(&b'k');
        let v = bytes.contains(&b'v');
        match (k, v) {
            (false, false) => WeakMode::Strong,
            (true, false) => WeakMode::Keys,
            (false, true) => WeakMode::Values,
            (true, true) => WeakMode::Both,
        }
    }
}

/// A table.
#[derive(Debug, Default)]
pub(crate) struct Table {
    /// The values of the keys 1..=len; a `nil` inside is a hole.
    array: Vec<SlotVal>,
    /// Combined hash storage (length is 0 or a power of two >= 4):
    /// `entries[0..hash_len]` holds entries in strict insertion order (a `nil` value is a tombstone that
    /// keeps its place for `next`), while `entries[b].head` is the 1-based head of hash bucket `b`.
    entries: Vec<Entry>,
    pub(crate) metatable: Option<LocalHandle>,
    /// Number of populated (live + tombstone) entries at the prefix of `entries`.
    hash_len: u32,
    /// Hint for `next`/`pairs` cursor position in `entries` (purely a lookup speedup; never observable).
    next_hint: Cell<u32>,
    /// Cached slot index of `"__index"` in `entries` (purely a lookup speedup; validated by key match).
    index_slot: Cell<u32>,
    /// Negative metamethod bitmask: bit `tm` is set iff this table definitely lacks metamethod `tm`.
    /// Cleared to `0` whenever any hash entry is written or removed.
    tmcache: Cell<u16>,
    /// Cached [`WeakMode`] parsed from this table's own `"__mode"` field (for O(1) lookup when used as a metatable).
    pub(crate) meta_mode: WeakMode,
    /// Whether this table was created as a `newproxy(true)` metatable.
    pub(crate) proxy_meta: bool,
}

/// Why `next` found no entry to return.
pub(crate) enum NextError {
    /// The key is not in the table.
    InvalidKey,
    /// The next entry lies past the empty slots the caller can pay to step over.
    Unaffordable,
}

impl Table {
    /// An empty table with room for `array` array items and `hash` other keys; it holds `planned_bytes(array, hash)`.
    pub(crate) fn with_capacity(array: usize, hash: usize) -> Table {
        let cap = Self::hash_capacity(hash).expect("a table's planned storage is addressable");
        let table = Self::with_hash_capacity(array, cap);
        debug_assert_eq!(
            table.bytes(),
            Self::planned_bytes(array, hash).expect("planned bytes")
        );
        table
    }

    /// An empty table with exact power-of-two hash slot count `hash_cap` (0 or power of two >= 4).
    pub(crate) fn with_hash_capacity(array: usize, hash_cap: usize) -> Table {
        #[cfg(test)]
        tests::note_storage_construction();
        Table {
            array: Vec::with_capacity(array),
            entries: vec![Entry::EMPTY; hash_cap],
            metatable: None,
            hash_len: 0,
            next_hint: Cell::new(0),
            index_slot: Cell::new(0),
            tmcache: Cell::new(0),
            meta_mode: WeakMode::Strong,
            proxy_meta: false,
        }
    }

    /// Builds a record table directly from distinct string keys and values (skipping nil values so
    /// insertion order and `next()` invalid-key behavior match `NewTable` + `SetField` exactly).
    pub(crate) fn from_record(
        keys: &[LocalHandle],
        values: &[SlotVal],
        index_name: LocalHandle,
        hash_of: impl Fn(LocalHandle) -> u64,
    ) -> Table {
        let mut table = Table::with_capacity(0, keys.len());
        let mask = table.entries.len() - 1;
        let mut slot = 0usize;
        for (&ks, &val) in keys.iter().zip(values) {
            if val.is_nil() {
                continue;
            }
            let h32 = hash_of(ks) as u32;
            let bucket = (h32 as usize) & mask;
            let prev = table.entries[bucket].head;
            let entry = &mut table.entries[slot];
            entry.key = SlotVal::String(ks);
            entry.value = val;
            entry.hash = h32;
            entry.next = prev;
            table.entries[bucket].head = slot as u32 + 1;
            if ks == index_name {
                table.index_slot.set(slot as u32);
            }
            slot += 1;
        }
        table.hash_len = slot as u32;
        table
    }

    /// The bytes `with_capacity(array, hash)` will hold, known before any of it is allocated.
    pub(crate) fn planned_bytes(array: usize, hash: usize) -> Option<usize> {
        let cap = Self::hash_capacity(hash)?;
        crate::heap::TABLE_SIZE
            .checked_add(array.checked_mul(SLOT_BYTES)?)?
            .checked_add(cap.checked_mul(ENTRY_BYTES)?)
    }

    /// The bytes `clone_compact(array_end, live_hash)` will hold, sizing hash capacity with `rehash_hash_capacity`
    /// so cloning a full `2^k`-entry table leaves 25% free growth slack before the next insert.
    pub(crate) fn planned_clone_bytes(array_end: usize, live_hash: usize) -> Option<usize> {
        let cap = Self::clone_hash_capacity(live_hash)?;
        crate::heap::TABLE_SIZE
            .checked_add(array_end.checked_mul(SLOT_BYTES)?)?
            .checked_add(cap.checked_mul(ENTRY_BYTES)?)
    }

    /// Hash slot count for a cloned table: 0 when empty, otherwise `rehash_hash_capacity(live_hash, 0)`.
    fn clone_hash_capacity(live_hash: usize) -> Option<usize> {
        if live_hash == 0 {
            return Some(0);
        }
        luagee_core::table::rehash_hash_capacity(live_hash, 0)
    }

    /// The power-of-two entry/bucket capacity reserved for `hash` keys: none for none, else at least 4.
    fn hash_capacity(hash: usize) -> Option<usize> {
        if hash == 0 {
            return Some(0);
        }
        Some(hash.checked_next_power_of_two()?.max(4))
    }

    /// The bytes this table holds, as the interpreter counts them.
    pub(crate) fn bytes(&self) -> usize {
        crate::heap::TABLE_SIZE
            + self.array.capacity() * SLOT_BYTES
            + self.entries.capacity() * ENTRY_BYTES
    }

    #[inline(always)]
    pub(crate) fn lacks_tm(&self, tm: u8) -> bool {
        self.tmcache.get() & (1u16 << tm) != 0
    }

    #[inline(always)]
    pub(crate) fn clear_tmcache(&self) {
        self.tmcache.set(0);
    }

    #[cold]
    #[inline(never)]
    fn get_metamethod_slow(&self, tm: u8, name: LocalHandle, hash: u64) -> SlotVal {
        let bit = 1u16 << tm;
        if let Some(found) = self.find(SlotVal::String(name), hash) {
            if tm == TM_INDEX {
                self.index_slot.set(found as u32);
            }
            let val = self.entries[found].value;
            if val.is_nil() {
                self.tmcache.set(self.tmcache.get() | bit);
            }
            val
        } else {
            self.tmcache.set(self.tmcache.get() | bit);
            SlotVal::Nil
        }
    }

    /// Cached lookup of metamethod `tm` (`name`, `hash`) on a metatable, recording negative hits in `tmcache`.
    #[inline(always)]
    pub(crate) fn get_metamethod(
        &self,
        tm: u8,
        name: LocalHandle,
        hash: impl FnOnce() -> u64,
    ) -> SlotVal {
        let bit = 1u16 << tm;
        if self.tmcache.get() & bit != 0 {
            return SlotVal::Nil;
        }
        if self.hash_len == 0 {
            self.tmcache.set(self.tmcache.get() | bit);
            return SlotVal::Nil;
        }
        if tm == TM_INDEX {
            let slot = self.index_slot.get() as usize;
            if slot < self.hash_len as usize {
                let entry = &self.entries[slot];
                if matches!(entry.key, SlotVal::String(k) if k == name) {
                    if entry.value.is_nil() {
                        self.tmcache.set(self.tmcache.get() | bit);
                        return SlotVal::Nil;
                    }
                    return entry.value;
                }
            }
        }
        self.get_metamethod_slow(tm, name, hash())
    }

    /// Fast lookup of `self["__index"]` when it is a table, using `tmcache` + `index_slot` without hashing on hits.
    #[inline(always)]
    pub(crate) fn get_index_table(
        &self,
        index_name: LocalHandle,
        index_hash: impl FnOnce() -> u64,
    ) -> Option<LocalHandle> {
        match self.get_metamethod(TM_INDEX, index_name, index_hash) {
            SlotVal::Table(t) => Some(t),
            _ => None,
        }
    }

    /// Zero-call leaf fast path for `self["__index"]` in `run_hot_loop` (returns `None` on first miss so
    /// `get_field_miss_cont` primes `index_slot`).
    #[inline(always)]
    pub(crate) fn get_index_table_fast(&self, index_name: LocalHandle) -> Option<LocalHandle> {
        let slot = self.index_slot.get() as usize;
        if slot < self.hash_len as usize {
            let entry = &self.entries[slot];
            if matches!(entry.key, SlotVal::String(k) if k == index_name) {
                if let SlotVal::Table(t) = entry.value {
                    return Some(t);
                }
            }
        }
        None
    }

    #[inline(always)]
    pub(crate) fn entries_get(&self, slot: usize) -> Option<&Entry> {
        if slot < self.hash_len as usize {
            Some(&self.entries[slot])
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) fn entries_get_mut(&mut self, slot: usize) -> Option<&mut Entry> {
        if slot < self.hash_len as usize {
            self.tmcache.set(0);
            Some(&mut self.entries[slot])
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) fn array_mut(&mut self) -> &mut [SlotVal] {
        &mut self.array
    }

    #[inline(always)]
    pub(crate) fn has_hash(&self) -> bool {
        self.hash_len > 0
    }

    /// Appends `value` at `idx == self.array.len()` when spare array capacity exists and no hash entries can migrate.
    #[inline(always)]
    pub(crate) fn try_append_fast(&mut self, idx: usize, value: SlotVal) -> bool {
        if idx == self.array.len() && idx < self.array.capacity() && self.hash_len == 0 {
            self.array.push(value);
            true
        } else {
            false
        }
    }

    #[inline]
    fn array_slot(&self, key: SlotVal) -> Option<usize> {
        let SlotVal::Number(n) = key else {
            return None;
        };
        let i = crate::number::to_array_index(n)?;
        (i <= self.array.len()).then_some(i)
    }

    /// Finds `key` in the hash part via its single-allocation bucket chain.
    #[inline]
    pub(crate) fn find(&self, key: SlotVal, hash: u64) -> Option<usize> {
        if self.hash_len == 0 {
            return None;
        }
        let h32 = hash as u32;
        let mask = self.entries.len() - 1;
        let mut idx = self.entries[(h32 as usize) & mask].head;
        while idx != 0 {
            let e = (idx - 1) as usize;
            let entry = &self.entries[e];
            if entry.hash == h32 && entry.key == key {
                return Some(e);
            }
            idx = entry.next;
        }
        None
    }

    /// Fast lookup for a key in the hash part, returning `(value, entry_slot)`.
    #[inline]
    pub(crate) fn get_string_with_slot(&self, key: SlotVal, hash: u64) -> (SlotVal, Option<usize>) {
        match self.find(key, hash) {
            Some(e) => (self.entries[e].value, Some(e)),
            None => (SlotVal::Nil, None),
        }
    }

    /// Direct bucket-chain lookup for a string key (zero second-array hop, handles collisions cleanly).
    #[inline(always)]
    pub(crate) fn get_string_direct(&self, key: LocalHandle, hash: u64) -> Option<SlotVal> {
        if self.hash_len == 0 {
            return None;
        }
        let h32 = hash as u32;
        let mut idx = self.entries[(h32 as usize) & (self.entries.len() - 1)].head;
        while idx != 0 {
            let entry = &self.entries[(idx - 1) as usize];
            if entry.hash == h32 && matches!(entry.key, SlotVal::String(k) if k == key) {
                return (!entry.value.is_nil()).then_some(entry.value);
            }
            idx = entry.next;
        }
        None
    }

    /// Returns `true` when `key` is definitely absent (or nil) in the hash part (bounded chain walk).
    #[inline(always)]
    pub(crate) fn lacks_string_fast(&self, key: LocalHandle, hash: u64) -> bool {
        if self.hash_len == 0 {
            return true;
        }
        let h32 = hash as u32;
        let mut idx = self.entries[(h32 as usize) & (self.entries.len() - 1)].head;
        if idx == 0 {
            return true;
        }
        let mut steps = 0u32;
        loop {
            let entry = &self.entries[(idx - 1) as usize];
            if entry.hash == h32 && matches!(entry.key, SlotVal::String(k) if k == key) {
                return entry.value.is_nil();
            }
            idx = entry.next;
            if idx == 0 {
                return true;
            }
            steps += 1;
            if steps == 8 {
                return false;
            }
        }
    }

    /// The value at the integer key `i`, without metamethods.
    #[inline]
    pub(crate) fn get_int(&self, i: i64, hasher: &KeyHasher) -> SlotVal {
        if i >= 1 && (i as u64) <= self.array.len() as u64 {
            return self.array[i as usize - 1];
        }
        let key = SlotVal::Number(i as f64);
        self.find(key, hasher.number(i as f64))
            .map_or(SlotVal::Nil, |e| self.entries[e].value)
    }

    /// Fast dense array population for `Op::SetList` into a freshly preallocated table with no hash keys.
    /// Writes as many contiguous non-nil leading elements as fit without reallocating, returning `(written, fuel_cost)`
    /// (`1` fuel for an existing slot overwrite, `2` fuel for an append — matching `raw_set_budgeted` + `migration_count`).
    #[inline]
    pub(crate) fn fast_set_dense_array(&mut self, idx0: usize, values: &[SlotVal]) -> (usize, u64) {
        if self.metatable.is_some()
            || self.hash_len != 0
            || idx0 > self.array.len()
            || idx0.saturating_add(values.len()) > self.array.capacity()
        {
            return (0, 0);
        }
        let mut fuel_cost = 0u64;
        for (i, &val) in values.iter().enumerate() {
            let slot = idx0 + i;
            if slot < self.array.len() {
                self.array[slot] = val;
                fuel_cost += 1;
            } else if val.is_nil() {
                return (i, fuel_cost);
            } else {
                self.array.push(val);
                fuel_cost += 2;
            }
        }
        (values.len(), fuel_cost)
    }

    /// Writes a value, funding copying, migration, rehashing and allocation before structural changes.
    /// Returns `Some(slot)` when written into `entries[slot]`.
    #[cfg(test)]
    pub(crate) fn set(
        &mut self,
        key: SlotVal,
        hash: impl FnOnce() -> u64,
        value: SlotVal,
        hasher: &KeyHasher,
        budget: &mut WriteBudget<'_>,
    ) -> Result<Option<usize>, LuaError> {
        self.set_with_refund(key, hash, value, hasher, budget, true)
            .map(|(slot, _)| slot)
    }

    /// Writes a value, returning `(hash_slot, refunded_bytes)` when structural demotion or hash compaction
    /// released oversized storage.
    pub(crate) fn set_with_refund(
        &mut self,
        key: SlotVal,
        hash: impl FnOnce() -> u64,
        value: SlotVal,
        hasher: &KeyHasher,
        budget: &mut WriteBudget<'_>,
        allow_shrink: bool,
    ) -> Result<(Option<usize>, usize), LuaError> {
        if let Some(i) = self.array_slot(key) {
            if i < self.array.len() {
                self.array[i] = value;
                return Ok((None, 0));
            }
            if value == SlotVal::Nil {
                debug_assert!(
                    self.find(key, hash())
                        .is_none_or(|entry| self.entries[entry].value == SlotVal::Nil),
                    "the next array key has no live hash entry"
                );
                return Ok((None, 0));
            }
            let freed = self.append(value, hasher, budget)?;
            return Ok((None, freed));
        }
        let hash = hash();
        if let Some(e) = self.find(key, hash) {
            self.entries[e].value = value;
            self.tmcache.set(0);
            return Ok((Some(e), 0));
        }
        if value == SlotVal::Nil {
            return Ok((None, 0));
        }
        let mut freed = 0usize;
        if self.hash_len as usize == self.entries.len() {
            freed = self.rehash(budget, allow_shrink)?;
        }
        let key = if key == SlotVal::Number(0.0) {
            SlotVal::Number(0.0)
        } else {
            key
        };
        let slot = self.hash_len as usize;
        let h32 = hash as u32;
        let bucket = (h32 as usize) & (self.entries.len() - 1);
        let prev = self.entries[bucket].head;
        let entry = &mut self.entries[slot];
        entry.key = key;
        entry.value = value;
        entry.hash = h32;
        entry.next = prev;
        self.entries[bucket].head = slot as u32 + 1;
        self.hash_len = slot as u32 + 1;
        self.tmcache.set(0);
        Ok((Some(slot), freed))
    }

    /// Rollback of an existing entry cannot allocate, migrate or rebuild, and must work with exhausted fuel.
    pub(crate) fn clear_existing(&mut self, key: SlotVal, hash: u64) {
        if let Some(index) = self.array_slot(key) {
            if index < self.array.len() {
                self.array[index] = SlotVal::Nil;
                return;
            }
        }
        if let Some(index) = self.find(key, hash) {
            self.entries[index].value = SlotVal::Nil;
            self.tmcache.set(0);
        }
    }

    fn reserve_array(
        &mut self,
        required: usize,
        budget: &mut WriteBudget<'_>,
    ) -> Result<(), LuaError> {
        if required <= self.array.capacity() {
            return Ok(());
        }
        let doubled = self
            .array
            .capacity()
            .checked_mul(2)
            .ok_or(LuaError::Limit(Limit::Memory))?;
        let rounded = required
            .checked_next_power_of_two()
            .ok_or(LuaError::Limit(Limit::Memory))?;
        let capacity = doubled.max(rounded).max(4);
        let bytes = (capacity - self.array.capacity())
            .checked_mul(SLOT_BYTES)
            .ok_or(LuaError::Limit(Limit::Memory))?;
        budget(1 + self.array.len() as u64 / 8, bytes)?;
        self.array.reserve_exact(capacity - self.array.len());
        Ok(())
    }

    /// Plans all migration before mutation: fuel exhaustion cannot leave a partial contiguous array prefix.
    fn migration_count(
        &self,
        hasher: &KeyHasher,
        budget: &mut WriteBudget<'_>,
    ) -> Result<usize, LuaError> {
        let hlen = self.hash_len as usize;
        if hlen == 0 {
            budget(1, 0)?;
            return Ok(0);
        }
        for count in 0..=hlen {
            budget(1, 0)?;
            let next = self
                .array
                .len()
                .checked_add(2)
                .and_then(|n| n.checked_add(count))
                .ok_or(LuaError::Limit(Limit::Memory))?;
            crate::work::visit(crate::work::Work::Steps, 1);
            match self.find(SlotVal::Number(next as f64), hasher.number(next as f64)) {
                Some(e) if self.entries[e].value != SlotVal::Nil => {}
                _ => return Ok(count),
            }
        }
        unreachable!("a migration run cannot contain more distinct keys than the hash part")
    }

    /// Demotes a sparse leading-nil array (e.g. a sliding-window queue) into the hash part on growth, preserving
    /// exact insertion order (`1..=len` before existing hash entries) so `next`/`pairs` never scans dead prefixes.
    /// Returns `Ok(Some(freed_bytes))` when demoted, or `Ok(None)` when dense enough to stay an array.
    fn try_demote_sparse_array(
        &mut self,
        append_value: SlotVal,
        hasher: &KeyHasher,
        budget: &mut WriteBudget<'_>,
    ) -> Result<Option<usize>, LuaError> {
        let array_len = self.array.len();
        budget(1 + array_len as u64 / 8, 0)?;
        let live_array = self.array.iter().filter(|v| !v.is_nil()).count();
        if live_array.saturating_mul(2) > array_len {
            return Ok(None);
        }
        let old_hash_len = self.hash_len as usize;
        if old_hash_len > 0 {
            budget(1 + old_hash_len as u64 / 8, 0)?;
        }
        let live_hash = self.entries[..old_hash_len]
            .iter()
            .filter(|e| !e.value.is_nil())
            .count();
        let total_live = live_array
            .checked_add(live_hash)
            .and_then(|n| n.checked_add(1))
            .ok_or(LuaError::Limit(Limit::Memory))?;
        let new_len = luagee_core::table::rehash_hash_capacity(total_live, self.entries.len())
            .ok_or(LuaError::Limit(Limit::Memory))?;
        let growth = new_len.saturating_sub(self.entries.capacity());
        let bytes = growth
            .checked_mul(ENTRY_BYTES)
            .ok_or(LuaError::Limit(Limit::Memory))?;
        let work = array_len
            .saturating_add(old_hash_len)
            .saturating_add(new_len)
            .saturating_add(total_live.saturating_mul(2));
        budget(1 + work as u64 / 8, bytes)?;
        if growth > 0 {
            self.entries.reserve_exact(new_len - self.entries.len());
        }
        if new_len > self.entries.len() {
            self.entries.resize(new_len, Entry::EMPTY);
        }
        // Compact live hash entries in-place to 0..live_hash.
        let mut write = 0usize;
        for read in 0..old_hash_len {
            let e = self.entries[read];
            if !e.value.is_nil() {
                self.entries[write] = Entry {
                    key: e.key,
                    value: e.value,
                    hash: e.hash,
                    head: 0,
                    next: 0,
                };
                write += 1;
            }
        }
        debug_assert_eq!(write, live_hash);
        // Append live array entries after existing hash entries, then rotate so array keys precede hash keys.
        for (i, &val) in self.array.iter().enumerate() {
            if !val.is_nil() {
                let k = (i + 1) as f64;
                self.entries[write] = Entry {
                    key: SlotVal::Number(k),
                    value: val,
                    hash: hasher.number(k) as u32,
                    head: 0,
                    next: 0,
                };
                write += 1;
            }
        }
        self.entries[..write].rotate_right(live_array);
        let next_key = (array_len + 1) as f64;
        self.entries[write] = Entry {
            key: SlotVal::Number(next_key),
            value: append_value,
            hash: hasher.number(next_key) as u32,
            head: 0,
            next: 0,
        };
        write += 1;
        debug_assert_eq!(write, total_live);
        for slot in write..self.entries.len() {
            self.entries[slot] = Entry::EMPTY;
        }
        let freed = if self.array.capacity() >= 128 {
            let old_bytes = self.array.capacity() * SLOT_BYTES;
            self.array = Vec::new();
            old_bytes
        } else {
            self.array.clear();
            0
        };
        self.hash_len = write as u32;
        self.rebuild_buckets();
        self.next_hint.set(0);
        self.index_slot.set(0);
        self.tmcache.set(0);
        Ok(Some(freed))
    }

    fn append(
        &mut self,
        value: SlotVal,
        hasher: &KeyHasher,
        budget: &mut WriteBudget<'_>,
    ) -> Result<usize, LuaError> {
        if self.array.len() == self.array.capacity()
            && self.array.len() >= 16
            && self.array[0].is_nil()
            && let Some(freed) = self.try_demote_sparse_array(value, hasher, budget)?
        {
            return Ok(freed);
        }
        let count = self.migration_count(hasher, budget)?;
        // Moving a planned key looks it up again: paid before anything moves.
        if count > 0 {
            budget(count as u64, 0)?;
        }
        let required = self
            .array
            .len()
            .checked_add(1)
            .and_then(|n| n.checked_add(count))
            .ok_or(LuaError::Limit(Limit::Memory))?;
        self.reserve_array(required, budget)?;
        self.array.push(value);
        for _ in 0..count {
            crate::work::visit(crate::work::Work::Steps, 1);
            let next = (self.array.len() + 1) as f64;
            let entry = self
                .find(SlotVal::Number(next), hasher.number(next))
                .expect("a planned live migration");
            self.array.push(self.entries[entry].value);
            self.entries[entry].value = SlotVal::Nil;
        }
        Ok(0)
    }

    fn rehash(
        &mut self,
        budget: &mut WriteBudget<'_>,
        allow_shrink: bool,
    ) -> Result<usize, LuaError> {
        let old_len = self.hash_len as usize;
        budget(1 + old_len as u64 / 8, 0)?;
        crate::work::visit(crate::work::Work::Slots, old_len);
        let live = self.entries[..old_len]
            .iter()
            .filter(|e| !e.value.is_nil())
            .count();
        let needed = live.checked_add(1).ok_or(LuaError::Limit(Limit::Memory))?;
        let current_cap = self.entries.len();
        let new_len = if allow_shrink && current_cap >= 128 {
            let compact_cap = luagee_core::table::rehash_hash_capacity(needed, 0)
                .ok_or(LuaError::Limit(Limit::Memory))?;
            if compact_cap.saturating_mul(4) <= current_cap {
                compact_cap
            } else {
                luagee_core::table::rehash_hash_capacity(needed, current_cap)
                    .ok_or(LuaError::Limit(Limit::Memory))?
            }
        } else {
            luagee_core::table::rehash_hash_capacity(needed, current_cap)
                .ok_or(LuaError::Limit(Limit::Memory))?
        };
        let old_cap = self.entries.capacity();
        let growth = new_len.saturating_sub(old_cap);
        let bytes = growth
            .checked_mul(ENTRY_BYTES)
            .ok_or(LuaError::Limit(Limit::Memory))?;
        let work = old_len
            .saturating_add(new_len)
            .saturating_add(live.saturating_mul(2));
        budget(1 + work as u64 / 8, bytes)?;
        crate::work::visit(crate::work::Work::Slots, work);
        let freed = if new_len < old_cap {
            let mut fresh = Vec::with_capacity(new_len);
            for &e in &self.entries[..old_len] {
                if !e.value.is_nil() {
                    fresh.push(Entry {
                        key: e.key,
                        value: e.value,
                        hash: e.hash,
                        head: 0,
                        next: 0,
                    });
                }
            }
            debug_assert_eq!(fresh.len(), live);
            fresh.resize(new_len, Entry::EMPTY);
            self.entries = fresh;
            self.hash_len = live as u32;
            (old_cap - self.entries.capacity()) * ENTRY_BYTES
        } else {
            if growth > 0 {
                self.entries.reserve_exact(new_len - self.entries.len());
            }
            let mut write = 0usize;
            for read in 0..old_len {
                let e = self.entries[read];
                if !e.value.is_nil() {
                    self.entries[write] = Entry {
                        key: e.key,
                        value: e.value,
                        hash: e.hash,
                        head: 0,
                        next: 0,
                    };
                    write += 1;
                }
            }
            debug_assert_eq!(write, live);
            for slot in write..self.entries.len() {
                self.entries[slot] = Entry::EMPTY;
            }
            if new_len > self.entries.len() {
                self.entries.resize(new_len, Entry::EMPTY);
            }
            self.hash_len = write as u32;
            0
        };
        self.rebuild_buckets();
        self.next_hint.set(0);
        self.index_slot.set(0);
        self.tmcache.set(0);
        Ok(freed)
    }

    fn rebuild_buckets(&mut self) {
        let mask = self.entries.len() - 1;
        for slot in 0..self.hash_len as usize {
            let bucket = (self.entries[slot].hash as usize) & mask;
            let prev = self.entries[bucket].head;
            self.entries[slot].next = prev;
            self.entries[bucket].head = slot as u32 + 1;
        }
    }

    /// Recomputes every entry's hash and rebuilds the bucket chains in place (zero allocation).
    pub(crate) fn rehash_in_place(&mut self, mut hash_of: impl FnMut(SlotVal) -> u64) {
        if self.entries.is_empty() {
            return;
        }
        for e in &mut self.entries {
            e.head = 0;
            e.next = 0;
        }
        let mask = self.entries.len() - 1;
        for slot in 0..self.hash_len as usize {
            let key = self.entries[slot].key;
            if key.is_nil() {
                self.entries[slot].hash = 0;
                continue;
            }
            let h32 = hash_of(key) as u32;
            self.entries[slot].hash = h32;
            let bucket = (h32 as usize) & mask;
            let prev = self.entries[bucket].head;
            self.entries[slot].next = prev;
            self.entries[bucket].head = slot as u32 + 1;
        }
    }

    /// The length operator: a border (a non-nil `t[n]` with a nil `t[n + 1]`, or 0), found the same way every time.
    pub(crate) fn border(&self) -> usize {
        let n = self.array.len();
        if n == 0 || self.array[n - 1] != SlotVal::Nil {
            return n;
        }
        let (mut low, mut high) = (0, n);
        while high - low > 1 {
            let middle = (low + high) / 2;
            if self.array[middle - 1] == SlotVal::Nil {
                high = middle;
            } else {
                low = middle;
            }
        }
        low
    }

    /// The entry after `key` (nil: the first), for `next` and `pairs`, and how many empty slots it stepped over (the
    /// work the caller pays for), stepping over no more than `limit`.
    #[inline(always)]
    fn next_from(
        &self,
        start: usize,
        limit: usize,
    ) -> Result<(Option<(SlotVal, SlotVal)>, usize), NextError> {
        // The next live slot costs nothing, so look one slot past the affordable holes.
        let end = start
            .saturating_add(limit)
            .saturating_add(1)
            .min(self.slots());
        let split = self.array.len();
        let array = &self.array[start.min(split)..end.min(split)];
        if let Some(offset) = first_live_slot(array) {
            crate::work::visit(crate::work::Work::Steps, offset);
            let key = SlotVal::Number((start + offset + 1) as f64);
            return Ok((Some((key, array[offset])), offset));
        }
        let entry_start = start.saturating_sub(split);
        let entries = &self.entries[entry_start..end.saturating_sub(split)];
        if let Some(offset) = entries.iter().position(|entry| !entry.value.is_nil()) {
            let skipped = array.len() + offset;
            crate::work::visit(crate::work::Work::Steps, skipped);
            let entry_idx = entry_start + offset;
            self.next_hint.set(entry_idx as u32);
            let entry = &entries[offset];
            return Ok((Some((entry.key, entry.value)), skipped));
        }
        let skipped = end - start;
        crate::work::visit(crate::work::Work::Steps, skipped.min(limit));
        if skipped > limit {
            return Err(NextError::Unaffordable);
        }
        Ok((None, skipped))
    }

    /// Leaf fast path for sequential `pairs(t)` iteration: resolves `nil`, array keys, or a `next_hint` hit
    /// without hashing or probing; returns `None` on hint miss or fuel exhaustion so the caller falls back.
    #[inline(always)]
    pub(crate) fn next_fast(
        &self,
        key: SlotVal,
        limit: usize,
    ) -> Option<(Option<(SlotVal, SlotVal)>, usize)> {
        let start = match key {
            SlotVal::Nil => 0,
            _ => match self.array_slot(key) {
                Some(i) if i < self.array.len() => i + 1,
                _ => {
                    let hint = self.next_hint.get() as usize;
                    match self.entries_get(hint) {
                        Some(e) if e.key == key => self.array.len() + hint + 1,
                        _ => return None,
                    }
                }
            },
        };
        self.next_from(start, limit).ok()
    }

    pub(crate) fn next(
        &self,
        key: SlotVal,
        hash: impl FnOnce() -> u64,
        limit: usize,
    ) -> Result<(Option<(SlotVal, SlotVal)>, usize), NextError> {
        let start = match key {
            SlotVal::Nil => 0,
            _ => match self.array_slot(key) {
                Some(i) if i < self.array.len() => i + 1,
                _ => {
                    let hint = self.next_hint.get() as usize;
                    let entry = match self.entries_get(hint) {
                        Some(e) if e.key == key => hint,
                        _ => self.find(key, hash()).ok_or(NextError::InvalidKey)?,
                    };
                    self.array.len() + entry + 1
                }
            },
        };
        self.next_from(start, limit)
    }

    /// Removes every key, keeping the storage (`table.clear`): as assigning nil to each, so a `next` loop over the
    /// table goes on.
    pub(crate) fn clear(&mut self) {
        self.array.fill(SlotVal::Nil);
        for entry in &mut self.entries[..self.hash_len as usize] {
            entry.value = SlotVal::Nil;
        }
        self.meta_mode = WeakMode::Strong;
        self.tmcache.set(0);
    }

    /// Clears a dead weak array slot to `nil` during weak-table clearing.
    #[inline]
    pub(crate) fn clear_array_slot(&mut self, index: usize) {
        self.array[index] = SlotVal::Nil;
    }

    /// Clears a dead weak hash entry during weak-table clearing.
    /// When `clear_key` is true (dead/unmarked key), the key is scrubbed to `Nil` so no dead handle remains in
    /// `entries`; when false (live key, dead weak value), the key stays in place so an active `next(t, key)` loop
    /// continues cleanly without raising `invalid key to 'next'`.
    #[inline]
    pub(crate) fn clear_weak_entry(&mut self, index: usize, clear_key: bool) {
        let entry = &mut self.entries[index];
        if clear_key {
            entry.key = SlotVal::Nil;
        }
        entry.value = SlotVal::Nil;
        self.tmcache.set(0);
    }

    /// Releases oversized hash storage when every populated entry has been scrubbed (`key == Nil && value == Nil`)
    /// by weak-key collection, preventing weak-key tables from permanently retaining dead tombstone storage.
    pub(crate) fn release_scrubbed_hash(&mut self) -> usize {
        if self.entries.len() < 128 {
            return 0;
        }
        let used = self.hash_len as usize;
        if self.entries[..used]
            .iter()
            .any(|e| !e.key.is_nil() || !e.value.is_nil())
        {
            return 0;
        }
        let freed = self.entries.capacity() * ENTRY_BYTES;
        self.entries = Vec::new();
        self.hash_len = 0;
        self.next_hint.set(0);
        self.index_slot.set(0);
        self.tmcache.set(0);
        freed
    }

    /// How many slots the table holds, set or not: the work of clearing it.
    pub(crate) fn slots(&self) -> usize {
        self.array.len() + self.hash_len as usize
    }

    /// The array part's values, for `unpack`, `concat` and the collector.
    pub(crate) fn array(&self) -> &[SlotVal] {
        &self.array
    }

    /// Moves every array value up `gap` slots, nils in front, as a window's prepend would (no write, no barrier): for
    /// the collector's test of `Heap::array_shifted`.
    #[cfg(test)]
    pub(crate) fn shift_array(&mut self, gap: usize) {
        self.array
            .splice(0..0, std::iter::repeat_n(SlotVal::Nil, gap));
    }

    /// How many hash entries the table holds, removed ones too: the collector's walk over them.
    pub(crate) fn entry_count(&self) -> usize {
        self.hash_len as usize
    }

    /// A hash entry's key and value (nil for a removed key), for the collector.
    pub(crate) fn entry(&self, index: usize) -> (SlotVal, SlotVal) {
        let entry = &self.entries[index];
        (entry.key, entry.value)
    }

    /// The largest positive numeric key (`table.maxn`), found looking at no more than `limit` slots: the array's nil
    /// tail from its end, then every hash entry, removed or not. With the slots looked at; None when `limit` is short.
    pub(crate) fn max_integer_key(&self, limit: usize) -> Option<(f64, usize)> {
        let mut visited = 0;
        let mut most = 0.0;
        for (i, value) in self.array.iter().enumerate().rev() {
            if visited == limit {
                return None;
            }
            visited += 1;
            crate::work::visit(crate::work::Work::Slots, 1);
            if !value.is_nil() {
                most = (i + 1) as f64;
                break;
            }
        }
        for e in &self.entries[..self.hash_len as usize] {
            if visited == limit {
                return None;
            }
            visited += 1;
            crate::work::visit(crate::work::Work::Slots, 1);
            if !e.value.is_nil() {
                if let SlotVal::Number(n) = e.key {
                    if n > most {
                        most = n;
                    }
                }
            }
        }
        Some((most, visited))
    }

    /// Counts live entries (array + hash), looking at no more than `limit` slots.
    /// Returns `(count, visited)` or `None` when `limit` is exhausted.
    pub(crate) fn nkeys(&self, limit: usize) -> Option<(usize, usize)> {
        let mut visited = 0usize;
        let mut count = 0usize;
        for value in &self.array {
            if visited == limit {
                return None;
            }
            visited += 1;
            crate::work::visit(crate::work::Work::Slots, 1);
            if !value.is_nil() {
                count += 1;
            }
        }
        for entry in &self.entries[..self.hash_len as usize] {
            if visited == limit {
                return None;
            }
            visited += 1;
            crate::work::visit(crate::work::Work::Slots, 1);
            if !entry.value.is_nil() {
                count += 1;
            }
        }
        Some((count, visited))
    }

    /// Whether the table has zero live entries, looking at no more than `limit` slots.
    /// Returns `(is_empty, visited)` or `None` when `limit` is exhausted.
    pub(crate) fn is_empty_bounded(&self, limit: usize) -> Option<(bool, usize)> {
        let mut visited = 0usize;
        for value in &self.array {
            if visited == limit {
                return None;
            }
            visited += 1;
            crate::work::visit(crate::work::Work::Slots, 1);
            if !value.is_nil() {
                return Some((false, visited));
            }
        }
        for entry in &self.entries[..self.hash_len as usize] {
            if visited == limit {
                return None;
            }
            visited += 1;
            crate::work::visit(crate::work::Work::Slots, 1);
            if !entry.value.is_nil() {
                return Some((false, visited));
            }
        }
        Some((true, visited))
    }

    /// Whether the table is empty or contains only contiguous positive integer keys `1..=n`,
    /// looking at no more than `limit` slots. Returns `(is_array, visited)` or `None` when `limit` is exhausted.
    ///
    /// Because `Table::append` always migrates contiguous integer keys `L+1, L+2, ...` from `entries` into `array`,
    /// any live entry in `entries` implies either a non-positive-integer key or a hole at `L+1`.
    pub(crate) fn is_array_bounded(&self, limit: usize) -> Option<(bool, usize)> {
        let mut visited = 0usize;
        for entry in &self.entries[..self.hash_len as usize] {
            if visited == limit {
                return None;
            }
            visited += 1;
            crate::work::visit(crate::work::Work::Slots, 1);
            if !entry.value.is_nil() {
                return Some((false, visited));
            }
        }
        let mut seen_nil = false;
        for value in &self.array {
            if visited == limit {
                return None;
            }
            visited += 1;
            crate::work::visit(crate::work::Work::Slots, 1);
            if value.is_nil() {
                seen_nil = true;
            } else if seen_nil {
                return Some((false, visited));
            }
        }
        Some((true, visited))
    }

    /// Computes `(array_end, live_hash, visited)` for cloning or serializing, bounded by `limit` inspected slots.
    pub(crate) fn live_shape(&self, limit: usize) -> Option<(usize, usize, usize)> {
        let mut visited = 0usize;
        let mut array_end = 0usize;
        for (i, value) in self.array.iter().enumerate().rev() {
            if visited == limit {
                return None;
            }
            visited += 1;
            crate::work::visit(crate::work::Work::Slots, 1);
            if !value.is_nil() {
                array_end = i + 1;
                break;
            }
        }
        let mut live_hash = 0usize;
        for entry in &self.entries[..self.hash_len as usize] {
            if visited == limit {
                return None;
            }
            visited += 1;
            crate::work::visit(crate::work::Work::Slots, 1);
            if !entry.value.is_nil() {
                live_hash += 1;
            }
        }
        Some((array_end, live_hash, visited))
    }

    /// Creates a shallow copy with planned clone capacity (`rehash_hash_capacity`), preserving insertion order and
    /// hashes, without copying the metatable.
    pub(crate) fn clone_compact(&self, array_end: usize, live_hash: usize) -> Table {
        let cap = Self::clone_hash_capacity(live_hash)
            .expect("a cloned table's planned storage is addressable");
        let mut dst = Table::with_hash_capacity(array_end, cap);
        if array_end > 0 {
            dst.array.extend_from_slice(&self.array[..array_end]);
        }
        if live_hash > 0 {
            let mut slot = 0usize;
            for entry in &self.entries[..self.hash_len as usize] {
                if !entry.value.is_nil() {
                    dst.entries[slot] = Entry {
                        key: entry.key,
                        value: entry.value,
                        hash: entry.hash,
                        head: 0,
                        next: 0,
                    };
                    slot += 1;
                }
            }
            dst.hash_len = slot as u32;
            dst.rebuild_buckets();
        }
        dst.meta_mode = self.meta_mode;
        dst
    }
}

/// The slice is already bounded by the available scan fuel. Skip four empty slots at a time.
#[inline]
fn first_live_slot(array: &[SlotVal]) -> Option<usize> {
    let (first, rest) = array.split_first()?;
    if !first.is_nil() {
        return Some(0);
    }
    let mut chunks = rest.chunks_exact(4);
    let mut base = 1;
    for chunk in chunks.by_ref() {
        if !(chunk[0].is_nil() & chunk[1].is_nil() & chunk[2].is_nil() & chunk[3].is_nil()) {
            return chunk
                .iter()
                .position(|value| !value.is_nil())
                .map(|offset| base + offset);
        }
        base += 4;
    }
    chunks
        .remainder()
        .iter()
        .position(|value| !value.is_nil())
        .map(|offset| base + offset)
}
