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

#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    pub(crate) key: SlotVal,
    pub(crate) value: SlotVal,
    pub(crate) hash: u64,
}

pub(crate) const ENTRY_BYTES: usize = 40;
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
    /// The other keys, in the order they arrived; a `nil` value is a removed key that keeps its place.
    entries: Vec<Entry>,
    /// Open addressing over `entries`: 0 is empty, else the entry's index + 1. A power of two, or empty.
    index: Vec<u32>,
    pub(crate) metatable: Option<LocalHandle>,
    /// Hint for `next`/`pairs` cursor position in `entries` (purely a lookup speedup; never observable).
    next_hint: Cell<u32>,
    /// Cached [`WeakMode`] parsed from this table's own `"__mode"` field (for O(1) lookup when used as a metatable).
    /// Fits in existing padding after `next_hint`, adding zero bytes to `Table` or `Slot<Table>`.
    pub(crate) meta_mode: WeakMode,
    /// Whether this table was created as a `newproxy(true)` metatable (fits in existing padding; zero byte cost).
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
        #[cfg(test)]
        tests::note_storage_construction();
        let (entries, index) =
            Self::hash_capacity(hash).expect("a table's planned storage is addressable");
        Table {
            array: Vec::with_capacity(array),
            entries: Vec::with_capacity(entries),
            index: vec![0; index],
            metatable: None,
            next_hint: Cell::new(0),
            meta_mode: WeakMode::Strong,
            proxy_meta: false,
        }
    }

    /// The bytes `with_capacity(array, hash)` will hold, known before any of it is allocated.
    pub(crate) fn planned_bytes(array: usize, hash: usize) -> Option<usize> {
        let (entries, index) = Self::hash_capacity(hash)?;
        crate::heap::TABLE_SIZE
            .checked_add(array.checked_mul(SLOT_BYTES)?)?
            .checked_add(entries.checked_mul(ENTRY_BYTES)?)?
            .checked_add(index.checked_mul(4)?)
    }

    /// The entries and index slots reserved for `hash` keys: none for none, else at least four entries (as growing
    /// from empty gives) and an index at most half full.
    fn hash_capacity(hash: usize) -> Option<(usize, usize)> {
        if hash == 0 {
            return Some((0, 0));
        }
        let index = hash.checked_mul(2)?.checked_next_power_of_two()?.max(4);
        Some((hash.max(4), index))
    }

    /// The bytes this table holds, as the interpreter counts them.
    pub(crate) fn bytes(&self) -> usize {
        crate::heap::TABLE_SIZE
            + self.array.capacity() * SLOT_BYTES
            + self.entries.capacity() * ENTRY_BYTES
            + self.index.capacity() * 4
    }

    #[inline(always)]
    pub(crate) fn entries_get(&self, slot: usize) -> Option<&Entry> {
        self.entries.get(slot)
    }

    #[inline(always)]
    pub(crate) fn entries_get_mut(&mut self, slot: usize) -> Option<&mut Entry> {
        self.entries.get_mut(slot)
    }

    #[inline(always)]
    pub(crate) fn array_mut(&mut self) -> &mut [SlotVal] {
        &mut self.array
    }

    #[inline(always)]
    pub(crate) fn has_hash(&self) -> bool {
        !self.index.is_empty()
    }

    /// Appends `value` at `idx == self.array.len()` when spare array capacity exists and no hash entries can migrate.
    #[inline(always)]
    pub(crate) fn try_append_fast(&mut self, idx: usize, value: SlotVal) -> bool {
        if idx == self.array.len() && idx < self.array.capacity() && self.entries.is_empty() {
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

    /// Finds `key` in the hash part, returning `Ok(entry_index)` or `Err(empty_index_slot)` for insertion.
    #[inline]
    fn probe(&self, key: SlotVal, hash: u64) -> Result<usize, usize> {
        let mask = self.index.len() - 1;
        let mut slot = hash as usize & mask;
        loop {
            let entry = self.index[slot];
            if entry == 0 {
                return Err(slot);
            }
            let idx = entry as usize - 1;
            let found = &self.entries[idx];
            if found.hash == hash && found.key == key {
                return Ok(idx);
            }
            slot = (slot + 1) & mask;
        }
    }

    #[inline]
    pub(crate) fn find(&self, key: SlotVal, hash: u64) -> Option<usize> {
        if self.index.is_empty() {
            return None;
        }
        self.probe(key, hash).ok()
    }

    /// Fast lookup for a key in the hash part, returning `(value, entry_slot)`.
    #[inline]
    pub(crate) fn get_string_with_slot(&self, key: SlotVal, hash: u64) -> (SlotVal, Option<usize>) {
        match self.find(key, hash) {
            Some(e) => (self.entries[e].value, Some(e)),
            None => (SlotVal::Nil, None),
        }
    }

    /// Single-probe primary-bucket lookup for a string key (no collision loop, zero function calls).
    #[inline(always)]
    pub(crate) fn get_string_direct(&self, key: LocalHandle, hash: u64) -> Option<SlotVal> {
        if self.index.is_empty() {
            return None;
        }
        let slot = self.index[(hash as usize) & (self.index.len() - 1)];
        if slot != 0 {
            let entry = &self.entries[slot as usize - 1];
            if matches!(entry.key, SlotVal::String(k) if k == key) && !entry.value.is_nil() {
                return Some(entry.value);
            }
        }
        None
    }

    /// Returns `true` when `key` is definitely absent (or nil) in the hash part without probing past bucket 0.
    #[inline(always)]
    pub(crate) fn lacks_string_fast(&self, key: LocalHandle, hash: u64) -> bool {
        if self.index.is_empty() {
            return true;
        }
        let slot = self.index[(hash as usize) & (self.index.len() - 1)];
        if slot == 0 {
            return true;
        }
        let entry = &self.entries[slot as usize - 1];
        matches!(entry.key, SlotVal::String(k) if k == key) && entry.value.is_nil()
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

    /// Writes a value, funding copying, migration, rehashing and allocation before structural changes.
    /// Returns `Some(slot)` when written into `entries[slot]`.
    pub(crate) fn set(
        &mut self,
        key: SlotVal,
        hash: impl FnOnce() -> u64,
        value: SlotVal,
        hasher: &KeyHasher,
        budget: &mut WriteBudget<'_>,
    ) -> Result<Option<usize>, LuaError> {
        if let Some(i) = self.array_slot(key) {
            if i < self.array.len() {
                self.array[i] = value;
                return Ok(None);
            }
            if value == SlotVal::Nil {
                debug_assert!(
                    self.find(key, hash())
                        .is_none_or(|entry| self.entries[entry].value == SlotVal::Nil),
                    "the next array key has no live hash entry"
                );
                return Ok(None);
            }
            self.append(value, hasher, budget)?;
            return Ok(None);
        }
        let hash = hash();
        let empty_slot = if !self.index.is_empty() {
            match self.probe(key, hash) {
                Ok(e) => {
                    self.entries[e].value = value;
                    return Ok(Some(e));
                }
                Err(slot) => Some(slot),
            }
        } else {
            None
        };
        if value == SlotVal::Nil {
            return Ok(None);
        }
        let rehashed = if self.entries.len().saturating_add(1).saturating_mul(2) > self.index.len()
        {
            self.rehash(budget)?;
            true
        } else {
            false
        };
        self.reserve_entry(budget)?;
        let key = if key == SlotVal::Number(0.0) {
            SlotVal::Number(0.0)
        } else {
            key
        };
        let slot = self.entries.len();
        self.entries.push(Entry { key, value, hash });
        if let (false, Some(index_slot)) = (rehashed, empty_slot) {
            self.index[index_slot] = slot as u32 + 1;
        } else {
            self.place(slot);
        }
        Ok(Some(slot))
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
        }
    }

    fn reserve_entry(&mut self, budget: &mut WriteBudget<'_>) -> Result<(), LuaError> {
        if self.entries.len() < self.entries.capacity() {
            return Ok(());
        }
        let growth = self.entries.capacity().max(4);
        let bytes = growth
            .checked_mul(ENTRY_BYTES)
            .ok_or(LuaError::Limit(Limit::Memory))?;
        budget(1 + self.entries.len() as u64 / 8, bytes)?;
        self.entries.reserve_exact(growth);
        Ok(())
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
        if self.entries.is_empty() {
            budget(1, 0)?;
            return Ok(0);
        }
        for count in 0..=self.entries.len() {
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
    fn try_demote_sparse_array(
        &mut self,
        append_value: SlotVal,
        hasher: &KeyHasher,
        budget: &mut WriteBudget<'_>,
    ) -> Result<bool, LuaError> {
        let array_len = self.array.len();
        budget(1 + array_len as u64 / 8, 0)?;
        let live_array = self.array.iter().filter(|v| !v.is_nil()).count();
        if live_array.saturating_mul(2) > array_len {
            return Ok(false);
        }
        if !self.entries.is_empty() {
            budget(1 + self.entries.len() as u64 / 8, 0)?;
        }
        let live_hash = self.entries.iter().filter(|e| !e.value.is_nil()).count();
        let total_live = live_array
            .checked_add(live_hash)
            .and_then(|n| n.checked_add(1))
            .ok_or(LuaError::Limit(Limit::Memory))?;
        let index_size = total_live
            .checked_mul(2)
            .and_then(usize::checked_next_power_of_two)
            .ok_or(LuaError::Limit(Limit::Memory))?
            .max(4);
        let entries_cap = if total_live <= self.entries.capacity() {
            self.entries.capacity()
        } else {
            total_live
                .checked_next_power_of_two()
                .ok_or(LuaError::Limit(Limit::Memory))?
                .max(4)
        };
        let entries_growth = entries_cap - self.entries.capacity();
        let index_growth = index_size.saturating_sub(self.index.capacity());
        let bytes = entries_growth
            .checked_mul(ENTRY_BYTES)
            .and_then(|b| b.checked_add(index_growth.checked_mul(4)?))
            .ok_or(LuaError::Limit(Limit::Memory))?;
        let work = array_len
            .saturating_add(self.entries.len())
            .saturating_add(index_size)
            .saturating_add(self.index.len())
            .saturating_add(total_live.saturating_mul(2));
        budget(1 + work as u64 / 8, bytes)?;
        if index_growth > 0 {
            self.index.reserve_exact(index_size - self.index.len());
        }
        self.entries.retain(|entry| !entry.value.is_nil());
        if entries_growth > 0 {
            self.entries.reserve_exact(entries_cap - self.entries.len());
        }
        for (i, &val) in self.array.iter().enumerate() {
            if !val.is_nil() {
                let k = (i + 1) as f64;
                self.entries.push(Entry {
                    key: SlotVal::Number(k),
                    value: val,
                    hash: hasher.number(k),
                });
            }
        }
        self.entries.rotate_right(live_array);
        let next_key = (array_len + 1) as f64;
        self.entries.push(Entry {
            key: SlotVal::Number(next_key),
            value: append_value,
            hash: hasher.number(next_key),
        });
        self.array.clear();
        self.index.clear();
        self.index.resize(index_size, 0);
        for e in 0..self.entries.len() {
            self.place(e);
        }
        self.next_hint.set(0);
        Ok(true)
    }

    fn append(
        &mut self,
        value: SlotVal,
        hasher: &KeyHasher,
        budget: &mut WriteBudget<'_>,
    ) -> Result<(), LuaError> {
        if self.array.len() == self.array.capacity()
            && self.array.len() >= 16
            && self.array[0].is_nil()
            && self.try_demote_sparse_array(value, hasher, budget)?
        {
            return Ok(());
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
        Ok(())
    }

    fn rehash(&mut self, budget: &mut WriteBudget<'_>) -> Result<(), LuaError> {
        budget(1 + self.entries.len() as u64 / 8, 0)?;
        let live = self
            .entries
            .iter()
            .filter(|e| e.value != SlotVal::Nil)
            .count();
        let size = live
            .checked_add(1)
            .and_then(|n| n.checked_mul(2))
            .and_then(usize::checked_next_power_of_two)
            .ok_or(LuaError::Limit(Limit::Memory))?
            .max(4);
        let growth = size.saturating_sub(self.index.capacity());
        let bytes = growth
            .checked_mul(4)
            .ok_or(LuaError::Limit(Limit::Memory))?;
        let work = self
            .entries
            .len()
            .saturating_add(size)
            .saturating_add(self.index.len())
            .saturating_add(live);
        budget(1 + work as u64 / 8, bytes)?;
        if growth > 0 {
            self.index.reserve_exact(size - self.index.len());
        }
        self.entries.retain(|e| e.value != SlotVal::Nil);
        self.index.clear();
        self.index.resize(size, 0);
        for e in 0..self.entries.len() {
            self.place(e);
        }
        Ok(())
    }

    fn place(&mut self, entry: usize) {
        let mask = self.index.len() - 1;
        let mut slot = self.entries[entry].hash as usize & mask;
        while self.index[slot] != 0 {
            slot = (slot + 1) & mask;
        }
        self.index[slot] = entry as u32 + 1;
    }

    /// Recomputes every entry's hash and rebuilds the open-addressing index in place (zero allocation).
    pub(crate) fn rehash_in_place(&mut self, mut hash_of: impl FnMut(SlotVal) -> u64) {
        if self.index.is_empty() {
            return;
        }
        self.index.fill(0);
        for e in 0..self.entries.len() {
            let key = self.entries[e].key;
            if key.is_nil() {
                self.entries[e].hash = 0;
                continue;
            }
            self.entries[e].hash = hash_of(key);
            self.place(e);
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
                    match self.entries.get(hint) {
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
                    let entry = match self.entries.get(hint) {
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
        for entry in &mut self.entries {
            entry.value = SlotVal::Nil;
        }
        self.meta_mode = WeakMode::Strong;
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
    }

    /// How many slots the table holds, set or not: the work of clearing it.
    pub(crate) fn slots(&self) -> usize {
        self.array.len() + self.entries.len()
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
        self.entries.len()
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
        for e in &self.entries {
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
        for entry in &self.entries {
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
        for entry in &self.entries {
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
        for entry in &self.entries {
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
        for entry in &self.entries {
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

    /// Creates a shallow copy with exact planned capacity `(array_end, live_hash)`, preserving insertion order and
    /// hashes, without copying the metatable.
    pub(crate) fn clone_compact(&self, array_end: usize, live_hash: usize) -> Table {
        let mut dst = Table::with_capacity(array_end, live_hash);
        if array_end > 0 {
            dst.array.extend_from_slice(&self.array[..array_end]);
        }
        if live_hash > 0 {
            for entry in &self.entries {
                if !entry.value.is_nil() {
                    let slot = dst.entries.len();
                    dst.entries.push(*entry);
                    dst.place(slot);
                }
            }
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
