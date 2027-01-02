//! The collector: stop the world, mark, sweep. It runs only where the generated code polls it, so between two polls
//! no object moves or dies; what is live there is the shadow stack below `top`, the statics and the poll's own list.

use std::mem::{replace, take};

use super::async_rt::{self, Status, Thread};
use super::error::R;
use super::memory::{bytes_of, vacant};
use super::table::{Spare, Table};
use super::value::{NIL, Value};
use super::{Cold, Func, GLOBALS, Tm, User, UserData, Vm};

/// The least allocation between two collections, in bytes.
pub(super) const FLOOR: isize = 1 << 20;

/// Two collections in a row mark with one of these bits each; a free place has both. It counts as seen, so a reference
/// to it that is out of date leads nowhere.
pub(super) const FREE: u8 = 1 | 2;

/// What a dead object is marked with when a table still has it as a removed key. What it held is gone with it, but no
/// other object gets its place: that would pass for the key, by which a compiled loop over the table may still go on.
const TAKEN: u8 = 4;

/// So many places of an arena are swept, or passed over, together.
const BLOCK: usize = 256;

/// Under stress an arena of up to so many places grows rather than use one again: whoever goes on with an object the
/// collector was not told of finds its place empty, not another object that happens to do as well.
const UNUSED: usize = 2048;

/// What a sweep left in an arena: how many objects, and their bytes, and those the free places keep for the next ones.
#[derive(Clone, Copy, Default)]
pub(super) struct Lives {
    pub objects: usize,
    pub bytes: isize,
    pub kept: isize,
}

/// What a sweep finds in a place.
pub(super) enum Found {
    /// A living object of this size.
    Alive(isize),
    /// Nothing any more; so many bytes stay for the next object there.
    Dead(isize),
}

/// What the last sweep left in a block.
#[derive(Clone, Copy)]
struct Block {
    holds: bool,
    kept: u32,
}

/// The free places of an arena, each linked to the next one up.
#[derive(Default)]
pub(super) struct Places {
    /// The lowest, which the next object takes. 0 is none: the first place of an arena is never free.
    pub next: u32,
    blocks: Vec<Block>,
    /// How long the arena was when its free places were withdrawn: up to there nothing was made since.
    withdrawn: usize,
}

impl Places {
    /// Frees what is dead behind the first `kept` places of an arena, and tells what lives. `look` clears a dead object,
    /// or tells the size of a living one.
    ///
    /// Where no object went since the last sweep, all is as that one left it, and a block it emptied is passed over:
    /// a program that needed a large arena once does not pay for it at every collection.
    pub fn sweep<T>(
        &mut self,
        arena: &mut [T],
        kept: usize,
        link: impl Fn(&mut T, u32),
        mut look: impl FnMut(usize, &mut T) -> Found,
    ) -> Lives {
        let untouched = match take(&mut self.next) {
            0 => arena.len(),
            next => next as usize,
        };
        let withdrawn = take(&mut self.withdrawn);
        let mut lives = Lives::default();
        let blocks = arena[kept..].chunks_mut(BLOCK);
        let unknown = Block {
            holds: true,
            kept: 0,
        };
        self.blocks.resize(blocks.len(), unknown);
        for (n, (block, left)) in blocks.zip(&mut self.blocks).enumerate().rev() {
            let start = kept + n * BLOCK;
            if (start >= untouched || start + BLOCK <= withdrawn) && !left.holds {
                lives.kept += left.kept as isize;
                // Its links are there, but for the last, which leads out of it.
                if let Some(last) = block.last_mut() {
                    link(last, replace(&mut self.next, start as u32));
                }
                continue;
            }
            let (before, mut stays) = (lives.objects, 0);
            for (i, place) in block.iter_mut().enumerate().rev() {
                match look(start + i, place) {
                    Found::Alive(size) => {
                        lives.bytes += size;
                        lives.objects += 1;
                    }
                    Found::Dead(kept) => {
                        stays += kept;
                        link(place, replace(&mut self.next, (start + i) as u32));
                    }
                }
            }
            lives.kept += stays;
            *left = Block {
                holds: lives.objects > before,
                kept: stays as u32,
            };
        }
        lives
    }

    /// Gives back the end of an arena, behind the last object, and links the free places before it again.
    pub fn trim<T>(
        &mut self,
        arena: &mut Vec<T>,
        kept: usize,
        is_free: impl Fn(usize, &T) -> bool,
        link: impl Fn(&mut T, u32),
    ) {
        while arena.len() > kept && is_free(arena.len() - 1, &arena[arena.len() - 1]) {
            arena.pop();
        }
        arena.shrink_to_fit();
        self.blocks = Vec::new();
        if self.withdrawn > 0 {
            self.withdrawn = arena.len();
            return;
        }
        self.next = 0;
        for (i, place) in arena.iter_mut().enumerate().skip(kept).rev() {
            if is_free(i, place) {
                link(place, replace(&mut self.next, i as u32));
            }
        }
    }

    /// Has the next objects made at the end of an arena of some length, and leaves alone what is free in it.
    fn withdraw(&mut self, len: usize) {
        (self.next, self.withdrawn) = (0, len);
    }
}

/// How a table holds its keys and values, from its metatable's `__mode`.
#[derive(Clone, Copy, Default)]
struct Weak {
    keys: bool,
    values: bool,
}

const NO_WAIT: u32 = u32::MAX;
const WAIT_CHUNK_SHIFT: u32 = 12;
const WAIT_CHUNK_LEN: usize = 1 << WAIT_CHUNK_SHIFT;
const WAIT_CHUNK_MASK: usize = WAIT_CHUNK_LEN - 1;

const WAIT_BUCKET_BYTES: usize = 16;
const WAIT_CHUNK_HEADER_BYTES: usize = 48;
const WAIT_VALUE_BYTES: usize = 8;
const WAIT_NEXT_BYTES: usize = 4;

#[derive(Clone, Copy)]
struct WaitBucket {
    key: u64,
    epoch: u32,
    head: u32,
}

impl WaitBucket {
    const EMPTY: Self = Self {
        key: 0,
        epoch: 0,
        head: NO_WAIT,
    };
}

/// Structure-of-arrays chunk for waiting ephemeron links (12 bytes/node, 48 KiB per full 4096-entry chunk).
#[derive(Default)]
struct WaitChunk {
    values: Vec<Value>,
    next: Vec<u32>,
}

const _: () = {
    assert!(size_of::<WaitBucket>() <= WAIT_BUCKET_BYTES);
    assert!(size_of::<WaitChunk>() <= WAIT_CHUNK_HEADER_BYTES);
    assert!(size_of::<Value>() <= WAIT_VALUE_BYTES);
    assert!(size_of::<u32>() <= WAIT_NEXT_BYTES);
};

impl WaitChunk {
    fn new(first: bool) -> Self {
        if first {
            Self::default()
        } else {
            Self {
                values: Vec::with_capacity(WAIT_CHUNK_LEN),
                next: Vec::with_capacity(WAIT_CHUNK_LEN),
            }
        }
    }

    fn push(&mut self, value: Value, next: u32, first: bool) {
        if first && self.values.len() == self.values.capacity() {
            let cap = (self.values.capacity().saturating_mul(2)).clamp(16, WAIT_CHUNK_LEN);
            let add = cap - self.values.len();
            self.values.reserve_exact(add);
            self.next.reserve_exact(add);
        }
        self.values.push(value);
        self.next.push(next);
    }

    fn clear(&mut self) {
        self.values.clear();
        self.next.clear();
    }

    fn bytes(&self) -> usize {
        self.values.capacity() * WAIT_VALUE_BYTES + self.next.capacity() * WAIT_NEXT_BYTES
    }
}

/// Ephemeron waitlist indexed by unmarked collectable key object so each waiting entry is visited O(1) times.
///
/// Rehashes grow with slack (`3 * (waiting_keys + 1)` rounded up to a power of two) so waking and inserting at
/// exact power-of-two counts never triggers repeated rebuilds, nodes are stored in 4096-entry SoA chunks to
/// avoid large vector doubling spikes, and epoch clearing reuses storage across collections without reallocating.
pub(super) struct EphemeronWaitlist {
    buckets: Vec<WaitBucket>,
    chunks: Vec<WaitChunk>,
    node_count: usize,
    epoch: u32,
    waiting_keys: usize,
    occupied: usize,
    #[cfg(test)]
    rehashes: usize,
    #[cfg(test)]
    rehash_buckets: usize,
}

impl Default for EphemeronWaitlist {
    fn default() -> Self {
        Self {
            buckets: Vec::new(),
            chunks: Vec::new(),
            node_count: 0,
            epoch: 1,
            waiting_keys: 0,
            occupied: 0,
            #[cfg(test)]
            rehashes: 0,
            #[cfg(test)]
            rehash_buckets: 0,
        }
    }
}

impl EphemeronWaitlist {
    pub(super) fn size(&self) -> usize {
        self.buckets.capacity() * WAIT_BUCKET_BYTES
            + self.chunks.capacity() * WAIT_CHUNK_HEADER_BYTES
            + self.chunks.iter().map(WaitChunk::bytes).sum::<usize>()
    }

    #[inline]
    fn slot_of(key: u64, seed: u64, mask: usize) -> usize {
        let mut x = key ^ seed;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((x ^ (x >> 31)) as usize) & mask
    }

    #[inline]
    fn has_waiters(&self) -> bool {
        self.waiting_keys != 0
    }

    #[inline]
    fn node(&self, idx: u32) -> (Value, u32) {
        let chunk = &self.chunks[(idx >> WAIT_CHUNK_SHIFT) as usize];
        let at = (idx as usize) & WAIT_CHUNK_MASK;
        (chunk.values[at], chunk.next[at])
    }

    fn push_node(&mut self, value: Value, next: u32) -> u32 {
        let idx = self.node_count as u32;
        let chunk_idx = self.node_count >> WAIT_CHUNK_SHIFT;
        if chunk_idx == self.chunks.len() {
            self.chunks.push(WaitChunk::new(chunk_idx == 0));
        }
        self.chunks[chunk_idx].push(value, next, chunk_idx == 0);
        self.node_count += 1;
        idx
    }

    fn wait_on(&mut self, key: Value, value: Value, seed: u64) {
        debug_assert!(key.0 != 0 && key.is_object() && !key.is_heap_str());
        if (self.occupied + 1) * 2 > self.buckets.len() {
            let new_len = ((self.waiting_keys + 1) * 3)
                .next_power_of_two()
                .max(16)
                .max(self.buckets.len());
            self.rehash(new_len, seed);
        }
        let mask = self.buckets.len() - 1;
        let epoch = self.epoch;
        let mut slot = Self::slot_of(key.0, seed, mask);
        loop {
            let bucket = self.buckets[slot];
            if bucket.epoch != epoch {
                let node_idx = self.push_node(value, NO_WAIT);
                self.buckets[slot] = WaitBucket {
                    key: key.0,
                    epoch,
                    head: node_idx,
                };
                self.occupied += 1;
                self.waiting_keys += 1;
                return;
            }
            if bucket.key == key.0 {
                if bucket.head != NO_WAIT && self.node(bucket.head).0 == value {
                    return;
                }
                let node_idx = self.push_node(value, bucket.head);
                self.buckets[slot].head = node_idx;
                if bucket.head == NO_WAIT {
                    self.waiting_keys += 1;
                }
                return;
            }
            slot = (slot + 1) & mask;
        }
    }

    fn wake(&mut self, key: Value, seed: u64, gray: &mut Vec<Value>) {
        if self.waiting_keys == 0 {
            return;
        }
        let mask = self.buckets.len() - 1;
        let epoch = self.epoch;
        let mut slot = Self::slot_of(key.0, seed, mask);
        loop {
            let bucket = &mut self.buckets[slot];
            if bucket.epoch != epoch {
                return;
            }
            if bucket.key == key.0 {
                if bucket.head != NO_WAIT {
                    let mut idx = replace(&mut bucket.head, NO_WAIT);
                    self.waiting_keys -= 1;
                    while idx != NO_WAIT {
                        let (value, next) = self.node(idx);
                        gray.push(value);
                        idx = next;
                    }
                }
                return;
            }
            slot = (slot + 1) & mask;
        }
    }

    fn rehash(&mut self, new_len: usize, seed: u64) {
        #[cfg(test)]
        {
            self.rehashes += 1;
            self.rehash_buckets += self.buckets.len() + new_len;
        }
        let old = replace(&mut self.buckets, vec![WaitBucket::EMPTY; new_len]);
        let mask = new_len - 1;
        let epoch = self.epoch;
        let mut placed = 0usize;
        for bucket in old {
            if bucket.epoch == epoch && bucket.head != NO_WAIT {
                let mut slot = Self::slot_of(bucket.key, seed, mask);
                while self.buckets[slot].epoch == epoch {
                    slot = (slot + 1) & mask;
                }
                self.buckets[slot] = bucket;
                placed += 1;
            }
        }
        debug_assert_eq!(placed, self.waiting_keys);
        self.occupied = placed;
    }

    fn clear(&mut self) {
        for chunk in &mut self.chunks {
            chunk.clear();
        }
        self.node_count = 0;
        self.waiting_keys = 0;
        if self.occupied > 0 {
            self.occupied = 0;
            if self.epoch == u32::MAX {
                self.epoch = 1;
                self.buckets.fill(WaitBucket::EMPTY);
            } else {
                self.epoch += 1;
            }
        }
    }

    fn release(&mut self) {
        self.buckets = Vec::new();
        self.chunks = Vec::new();
        self.node_count = 0;
        self.waiting_keys = 0;
        self.occupied = 0;
        self.epoch = 1;
    }
}

#[derive(Default)]
struct Marker {
    epoch: u8,
    gray: Vec<Value>,
    /// Tables with weak keys or values met so far.
    weak: Vec<(usize, Weak)>,
    /// The objects among the removed keys of the tables met so far, which are not alive for that.
    removed: Vec<Value>,
    /// How many tables in `weak` have already been indexed into `waitlist`.
    weak_scanned: usize,
    /// Waiting ephemeron entries indexed by unmarked collectable key.
    waitlist: EphemeronWaitlist,
    /// Whether such tables lose nothing and no finalizer runs, and whether there was any of these to leave alone.
    spares: bool,
    spared: bool,
}

/// Whether there are weak tables or finalizers in a program that has none by itself. Its compiled code may leave things
/// to the collector that are still in use, as nobody could tell. Where such code is under way, that must not show.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Observers {
    /// There are none, as far as is known.
    None,
    /// The collector came by one, and left it alone. Compiled code gave a metatable a field whose name it did not know,
    /// or the runtime would have been told before.
    Found,
    /// There may be any: no code runs that minds.
    Expected,
}

/// Where finalizers are to run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Chance {
    /// In the middle of compiled code: only those do that it reckons with.
    Compiled,
    /// Where anybody's code may run.
    Open,
    /// Before a function of the host. That has room to run where others have none, and must not fail for them.
    Host,
}

/// Restores [`Vm::run_finalizers`] state on every exit path, including host-panic unwinds.
struct FinalizerScope<'a> {
    vm: &'a mut Vm,
    trust: super::call::Trust,
    base: usize,
}

impl Drop for FinalizerScope<'_> {
    fn drop(&mut self) {
        self.vm.x.finalizing -= 1;
        self.vm.x.trust = self.trust;
        self.vm.top = self.base;
    }
}

impl Vm {
    /// Collects once enough was allocated since the last time. `live` is what the polling code still needs. A finalizer
    /// can fail, and more can be alive than the limit on memory allows.
    #[inline(always)]
    pub fn poll(&mut self, live: &[Value]) -> R<()> {
        if self.debt > 0 {
            self.collect_unless_hosting(live, false)
        } else {
            Ok(())
        }
    }

    /// [`Vm::poll`] where anybody's code may run: the finalizers that had to wait for that do.
    pub(super) fn poll_openly(&mut self, live: &[Value]) -> R<()> {
        if self.x.observers == Observers::Found {
            self.notice_observers()?;
        }
        if self.debt > 0 {
            self.collect_unless_hosting(live, true)?;
        }
        if self.x.condemned.is_empty() {
            Ok(())
        } else {
            self.run_waiting(live, Chance::Open)
        }
    }

    /// Runs the finalizers that had to wait, where a function of the host is called: that may call anybody's code itself, so
    /// whoever calls it reckons with all that they may do. A compiled loop that has the host make objects may be the only
    /// code that runs, and they would pile up until it ends.
    #[inline(always)]
    pub(crate) fn finalize_waiting(&mut self, live: &[Value]) -> R<()> {
        let nothing = self.x.condemned.is_empty() && self.x.observers != Observers::Found;
        if nothing || !self.is_watching() {
            Ok(())
        } else {
            self.finalize_before_host(live)
        }
    }

    /// What the host's function fails with is said to be where that is called, and it is not called once the fuel ended.
    #[inline(never)]
    #[cold]
    fn finalize_before_host(&mut self, live: &[Value]) -> R<()> {
        if self.x.observers == Observers::Found {
            self.notice_observers()?;
        }
        let here = self.save_here();
        self.run_waiting(live, Chance::Host)?;
        self.restore_here(here);
        self.burn(0)
    }

    #[inline(never)]
    #[cold]
    fn run_waiting(&mut self, live: &[Value], chance: Chance) -> R<()> {
        if self.x.hosting > 0 || self.x.finalizing > 0 {
            return Ok(());
        }
        self.run_finalizers(live, chance)
    }

    /// [`Vm::poll`] in a program without finalizers and weak tables: nothing it can see happens.
    #[inline(always)]
    pub fn tidy(&mut self, live: &[Value]) -> R<()> {
        self.poll(live)
    }

    /// What a host's function holds nobody told the collector: it waits until that function is over. Nor does a finalizer
    /// make way for others, unless it asks for a collection itself. And where code is loaded, one may be of that code:
    /// then it must not run in the middle of a compiled function, which would not notice what it changes, but only where
    /// anybody's code may run (`openly`), or a function of the host does ([`Vm::finalize_waiting`]).
    #[inline(never)]
    #[cold]
    fn collect_unless_hosting(&mut self, live: &[Value], openly: bool) -> R<()> {
        if self.x.hosting > 0 {
            return self.check_ceiling();
        }
        self.free_dead(live, openly)?;
        if self.x.finalizing > 0 || self.x.condemned.is_empty() {
            return Ok(());
        }
        let chance = if openly || !self.is_watching() {
            Chance::Open
        } else {
            Chance::Compiled
        };
        self.run_finalizers(live, chance)
    }

    /// Frees what is dead without running queued finalizers.
    #[inline(never)]
    #[cold]
    pub(crate) fn collect_without_finalizers(&mut self, live: &[Value]) -> R<()> {
        if self.x.observers == Observers::Found {
            self.notice_observers()?;
        }
        self.free_dead(live, true)
    }

    /// Whether any dead userdata have queued `__gc` finalizers awaiting execution.
    #[inline]
    pub(crate) fn has_pending_finalizers(&self) -> bool {
        !self.x.condemned.is_empty()
    }

    /// Runs queued `__gc` finalizers in reverse creation order.
    #[inline(never)]
    #[cold]
    pub(crate) fn run_pending_finalizers(&mut self, live: &[Value]) -> R<()> {
        self.run_finalizers(live, Chance::Open)
    }

    /// Frees what is dead, and runs the finalizers.
    #[inline(never)]
    #[cold]
    pub fn collect(&mut self, live: &[Value]) -> R<()> {
        self.collect_without_finalizers(live)?;
        if self.x.condemned.is_empty() {
            Ok(())
        } else {
            self.run_finalizers(live, Chance::Open)
        }
    }

    fn free_dead(&mut self, live: &[Value], openly: bool) -> R<()> {
        if self.x.stress {
            self.check_facts()?;
        }
        self.x.collecting = true;
        self.x.epoch ^= FREE;
        self.x.round = self.x.round.wrapping_add(1);
        let mut m = Marker {
            epoch: self.x.epoch,
            spares: !openly && self.x.observers != Observers::Expected,
            waitlist: take(&mut self.x.waitlist),
            ..Marker::default()
        };
        m.gray.extend_from_slice(live);
        self.mark_roots(&mut m);
        self.trace(&mut m);
        self.clear_weak(&m, true);
        self.condemn(&mut m);
        if !m.gray.is_empty() && !m.waitlist.has_waiters() {
            m.weak_scanned = 0;
        }
        self.trace(&mut m);
        self.clear_weak(&m, false);
        self.hold_places(&m);
        m.waitlist.clear();
        self.x.waitlist = m.waitlist;
        if m.spared {
            self.x.observers = Observers::Found;
        }
        let live_bytes = self.sweep(m.epoch);
        self.x.collecting = false;
        (self.debt, self.x.base) = (0, live_bytes);
        debug_assert_eq!(self.held(), self.measure(), "what is held was counted");
        debug_assert_eq!(
            self.x.opaque_userdata_bytes,
            self.x
                .users
                .iter()
                .skip(1)
                .filter(|u| u.mark == m.epoch)
                .map(User::opaque_bytes)
                .sum::<isize>(),
            "opaque userdata bytes match live userdata"
        );
        self.collect_after(live_bytes.max(FLOOR));
        if self.x.stress {
            self.fall_due();
        }
        self.check_live()
    }

    /// What a collection costs in fuel: it looks at the values in use, and at every object, dead ones too
    /// (excluding opaque host and `string.buffer` backing bytes that the collector never scans).
    pub(super) fn collection_work(&self) -> u64 {
        let objects = self.tables.len()
            + self.funcs.len()
            + self.strs.len()
            + self.cells.len()
            + self.x.users.len();
        let bytes = self.memory().saturating_sub(self.x.opaque_userdata_bytes);
        luagee_core::fuel::collection(objects, usize::try_from(bytes).unwrap_or(0))
    }

    /// The bytes in use, as `collectgarbage("count")` reports them.
    pub fn memory(&self) -> isize {
        self.x.base + self.debt
    }

    /// Whether to collect at every chance.
    pub fn set_stress(&mut self, stress: bool) {
        self.x.stress = stress;
        if stress {
            self.fall_due();
        }
    }

    fn mark_roots(&mut self, m: &mut Marker) {
        m.gray.extend_from_slice(&self.stack[..self.top]);
        self.mark_statics(m);
        let x = &self.x;
        m.gray.extend_from_slice(&x.roots);
        m.gray.extend_from_slice(&x.pins);
        m.gray.extend(&x.condemned);
        m.gray.extend([x.err, x.string_meta]);
        x.trace.children(&mut m.gray);
        let active = x
            .threads
            .iter()
            .enumerate()
            .filter(|(_, t)| t.status == Status::Active);
        m.gray.extend(active.map(|(i, _)| Value::thread(i as u32)));
        let (tables, funcs) = (
            super::lib::TABLES + x.program.pinned_tables,
            1 + super::lib::FUNCTIONS + x.program.pinned_funcs,
        );
        m.gray.extend((0..tables as u32).map(Value::table));
        m.gray.extend((0..funcs as u32).map(Value::func));
    }

    /// The program's variables. Its globals are among them, and may be weak as any table's fields.
    fn mark_statics(&self, m: &mut Marker) {
        let (globals, first) = (&self.tables[GLOBALS.at()], self.x.program.first_global);
        if globals.meta == 0 || !globals.has_slots() || !self.weakness(globals, m).values {
            m.gray.extend_from_slice(&self.s);
            return;
        }
        let end = first + self.x.program.layouts[globals.layout as usize].len();
        let strings = self.s[first..end].iter().filter(|v| v.is_heap_str());
        m.gray.extend(strings);
        m.gray.extend(self.s[..first].iter().chain(&self.s[end..]));
    }

    fn trace(&mut self, m: &mut Marker) {
        let mut linear_passes = 0u8;
        loop {
            while let Some(value) = m.gray.pop() {
                self.visit(value, m);
            }
            if m.weak_scanned >= m.weak.len() {
                return;
            }
            if linear_passes < 2 && !m.waitlist.has_waiters() {
                // Shallow ephemeron tables converge in 1-2 linear scans without hashing dead weak keys into
                // the waitlist; deeper chains switch to the O(N) waitlist after two passes.
                linear_passes += 1;
                let mut marked = false;
                for i in m.weak_scanned..m.weak.len() {
                    let (table, weak) = m.weak[i];
                    if weak.keys && !weak.values {
                        for entry in self.tables[table].entries() {
                            if entry.value.is_object()
                                && self.is_marked(entry.key, m.epoch)
                                && !self.is_marked(entry.value, m.epoch)
                            {
                                m.gray.push(entry.value);
                                marked = true;
                            }
                        }
                    }
                }
                if !marked {
                    m.weak_scanned = m.weak.len();
                    return;
                }
                continue;
            }
            let scan_from = m.weak_scanned;
            m.weak_scanned = m.weak.len();
            // An entry with a weak key keeps its value only while something else keeps the key.
            for i in scan_from..m.weak_scanned {
                let (table, weak) = m.weak[i];
                if weak.keys && !weak.values {
                    for entry in self.tables[table].entries() {
                        if !entry.value.is_object() || self.is_marked(entry.value, m.epoch) {
                            continue;
                        }
                        if self.is_marked(entry.key, m.epoch) {
                            m.gray.push(entry.value);
                        } else {
                            m.waitlist.wait_on(entry.key, entry.value, self.seed.0);
                        }
                    }
                }
            }
        }
    }

    #[inline(always)]
    fn is_marked(&self, value: Value, epoch: u8) -> bool {
        let i = value.at();
        match value {
            _ if !value.is_object() => true,
            _ if value.is_table() => self.tables[i].mark & epoch != 0,
            _ if value.is_heap_str() => i < self.x.constants || self.strs[i].mark & epoch != 0,
            _ if value.is_func() => self.funcs[i].mark & epoch != 0,
            _ if value.is_user() => self.x.users[i].mark & epoch != 0,
            _ if value.is_cell() => self.x.cell_marks.get(i).is_some_and(|m| m & epoch != 0),
            _ => self.x.threads[i].mark & epoch != 0,
        }
    }

    fn visit(&mut self, value: Value, m: &mut Marker) {
        if self.is_marked(value, m.epoch) {
            return;
        }
        let i = value.at();
        if value.is_table() {
            let weak = self.weakness(&self.tables[i], m);
            let t = &mut self.tables[i];
            t.mark = m.epoch;
            if t.meta != 0 {
                m.gray.push(Value::table(t.meta));
            }
            // The names of fields in slots are strings, which no table lets go of.
            for fields in [&t.slots[..], &t.more[..]] {
                for value in fields {
                    // Strings lead nowhere, here as among the items.
                    if value.is_heap_str() {
                        self.strs[value.at()].mark = m.epoch;
                    } else if value.is_object() && !weak.values {
                        m.gray.push(*value);
                    }
                }
            }
            if weak.keys || weak.values {
                m.weak.push((i, weak));
            }
            if !weak.values {
                for item in &t.arr {
                    // Strings lead nowhere: many are seen here, and none has to wait.
                    if item.is_heap_str() {
                        self.strs[item.at()].mark = m.epoch;
                    } else if item.is_object() {
                        m.gray.push(*item);
                    }
                }
            }
            for entry in t.entries() {
                if !weak.keys && entry.key.is_object() {
                    // A removed name keeps its place in the order of `pairs`: it may be given a value again.
                    let stays = entry.value != NIL || entry.key.is_heap_str();
                    let list = if stays { &mut m.gray } else { &mut m.removed };
                    list.push(entry.key);
                }
                if !weak.keys && !weak.values && entry.value.is_object() {
                    m.gray.push(entry.value);
                }
            }
            // Strings are values, never removed from a weak table.
            if weak.keys || weak.values {
                let strings = t
                    .arr
                    .iter()
                    .copied()
                    .chain(t.entries().iter().flat_map(|e| [e.key, e.value]));
                m.gray.extend(strings.filter(|v| v.is_heap_str()));
            }
            if t.has_custom_order()
                && let Some(order) = self.x.orders.get(i)
            {
                for key in order.hash_keys() {
                    if key.is_heap_str() {
                        m.gray.push(key);
                    } else if key.is_object() && !weak.keys {
                        m.removed.push(key);
                    }
                }
            }
        } else if value.is_heap_str() {
            self.strs[i].mark = m.epoch;
        } else if value.is_func() {
            let f = &mut self.funcs[i];
            f.mark = m.epoch;
            m.gray
                .extend(f.up.iter().chain(f.more.iter()).filter(|v| v.is_object()));
            m.gray.push(Value::table(f.env));
        } else if value.is_user() {
            let user = &mut self.x.users[i];
            user.mark = m.epoch;
            m.gray.push(Value::table(user.meta));
            user.data.children(&mut m.gray);
        } else if value.is_cell() {
            if self.x.cell_marks.len() < self.cells.len() {
                self.x.cell_marks.resize(self.cells.len(), 0);
            }
            self.x.cell_marks[i] = m.epoch;
            m.gray.push(self.cells[i]);
        } else {
            let thread = &mut self.x.threads[i];
            thread.mark = m.epoch;
            thread.children(&mut m.gray);
            if let Some(trace) = self.x.traces.get(i) {
                trace.children(&mut m.gray);
            }
            m.gray.extend(self.x.loads.environment(i as u32));
        }
        if m.waitlist.has_waiters() {
            m.waitlist.wake(value, self.seed.0, &mut m.gray);
        }
    }

    #[inline]
    fn weakness(&self, t: &Table, m: &mut Marker) -> Weak {
        if t.meta == 0 {
            return Weak::default();
        }
        let mode = self.metamethod_of(t.meta, Tm::Mode);
        match mode.is_str() {
            true => self.weakness_of(mode, m),
            false => Weak::default(),
        }
    }

    #[inline(never)]
    fn weakness_of(&self, mode: Value, m: &mut Marker) -> Weak {
        let mut scratch = [0; 8];
        let mode = self.bytes(mode, &mut scratch);
        let weak = Weak {
            keys: mode.contains(&b'k'),
            values: mode.contains(&b'v'),
        };
        if m.spares && (weak.keys || weak.values) {
            m.spared = true;
            return Weak::default();
        }
        weak
    }

    /// Drops the entries of weak tables whose object died: values before finalizers run, keys after.
    fn clear_weak(&mut self, m: &Marker, before_finalizers: bool) {
        for &(table, weak) in &m.weak {
            let mut t = replace(&mut self.tables[table], Table::new(0));
            let dead = |v: Value| !self.is_marked(v, m.epoch) && v != Value::table(table as u32);
            // As a weak value, a userdata is gone once its finalizer ran, even if that kept it alive.
            let gone = |v: Value| dead(v) || (v.is_user() && !self.x.users[v.at()].finalize);
            // Whether a field is without a value now: most tables only hold items, or lose nothing.
            let mut lost = false;
            let mut globals = Vec::new();
            if weak.values {
                t.arr
                    .iter_mut()
                    .filter(|v| gone(**v))
                    .for_each(|v| *v = NIL);
                let fields = t.slots.iter_mut().chain(&mut t.more);
                for value in fields.filter(|v| gone(**v)) {
                    (*value, lost) = (NIL, true);
                }
                if table == GLOBALS.at() && t.has_slots() {
                    let first = self.x.program.first_global;
                    let end = first + self.x.program.layouts[t.layout as usize].len();
                    globals.extend((first..end).filter(|i| gone(self.s[*i])));
                    lost |= !globals.is_empty();
                }
            }
            // Until the finalizers ran nobody knows which keys are gone for good.
            let loses_keys = weak.keys && !before_finalizers;
            let len = t.hash_len as usize;
            for entry in &mut t.hash[..len] {
                let key_died = loses_keys && dead(entry.key);
                if key_died || (weak.values && gone(entry.value)) {
                    lost |= entry.key.is_str();
                    entry.value = NIL;
                    if key_died {
                        entry.key = NIL;
                    }
                    t.absent.set(0);
                }
            }
            if loses_keys
                && t.has_custom_order()
                && let Some(order) = self.x.orders.get(table)
            {
                let dead_order_keys: Vec<Value> =
                    order.hash_keys().filter(|key| dead(*key)).collect();
                let delta = self.x.orders.scrub_dead_keys(table, &dead_order_keys);
                self.count_aside(delta);
            }
            globals.into_iter().for_each(|i| self.s[i] = NIL);
            lost &= t.layout != 0;
            self.tables[table] = t;
            if lost {
                self.lose_fields(table);
            }
        }
    }

    /// Keeps the places of dead objects that are removed keys: see [`TAKEN`].
    fn hold_places(&mut self, m: &Marker) {
        for &key in &m.removed {
            if self.is_marked(key, m.epoch) {
                continue;
            }
            let i = key.at();
            let mark = if key.is_table() {
                &mut self.tables[i].mark
            } else if key.is_func() {
                &mut self.funcs[i].mark
            } else if key.is_user() {
                &mut self.x.users[i].mark
            } else {
                &mut self.x.threads[i].mark
            };
            *mark = TAKEN;
        }
    }

    /// Queues the dead userdata with a `__gc` metamethod, newest first; they live until it ran.
    fn condemn(&mut self, m: &mut Marker) {
        let mut condemned = Vec::new();
        for i in (0..self.x.users.len()).rev() {
            let user = &self.x.users[i];
            if user.mark != m.epoch
                && user.finalize
                && user.meta != 0
                && self.metamethod_of(user.meta, Tm::Gc) != NIL
            {
                condemned.push((user.serial, Value::user(i as u32)));
            }
        }
        if m.spares {
            m.spared |= !condemned.is_empty();
            m.gray.extend(condemned.into_iter().map(|(_, user)| user));
            return;
        }
        condemned.sort_unstable_by_key(|&(serial, _)| std::cmp::Reverse(serial));
        for (_, user) in condemned {
            self.x.users[user.at()].finalize = false;
            m.gray.push(user);
            self.x.condemned.push_back(user);
        }
    }

    /// Runs the queued finalizers. One that collects runs those after it before it ends itself; one that fails leaves
    /// them to the next collection, and its error to the code that asked for this one. The first that has no chance to run
    /// here waits, and so do all behind it: they run in their order.
    #[cold]
    fn run_finalizers(&mut self, live: &[Value], chance: Chance) -> R<()> {
        let base = self.top;
        self.reserve(live.len())?;
        self.stack[base..base + live.len()].copy_from_slice(live);
        self.top += live.len();
        self.x.finalizing += 1;
        let trust = std::mem::take(&mut self.x.trust);
        let scope = FinalizerScope {
            vm: self,
            trust,
            base,
        };
        loop {
            match scope.vm.x.condemned.front().copied() {
                None => break Ok(()),
                Some(user) => match scope.vm.finalize(user, chance) {
                    Ok(true) => {}
                    Ok(false) => break Ok(()),
                    Err(thrown) => break Err(thrown),
                },
            }
        }
    }

    /// Runs the finalizer of the first in the queue; false if it has to wait.
    fn finalize(&mut self, user: Value, chance: Chance) -> R<bool> {
        let finalizer = self.metamethod_of(self.x.users[user.at()].meta, Tm::Gc);
        // It may be gone since the userdata died.
        let gone = finalizer == NIL;
        if !gone {
            let runs = match chance {
                Chance::Compiled => self.is_expected(finalizer, user)?,
                Chance::Open => true,
                Chance::Host => self.has_room_for(finalizer),
            };
            if !runs {
                return Ok(false);
            }
            self.pay(4_u64)?;
        }
        self.x.condemned.pop_front();
        if !gone {
            self.x.began = true;
            self.with_c(|vm| vm.native_invoke(finalizer, &[user]))?;
        }
        Ok(true)
    }

    /// Frees what is dead. The bytes of the objects that live are returned; what else is held is counted aside.
    fn sweep(&mut self, epoch: u8) -> isize {
        let (strings, lasting) = self.sweep_strings(epoch);
        let Cold {
            free,
            spare,
            tables,
            funcs,
            cell_marks,
            users,
            opaque_userdata_bytes,
            threads,
            stress,
            hosted,
            texts,
            loads,
            traces,
            orders,
            table_reads,
            in_flight_misses,
            ..
        } = &mut *self.x;
        *texts = crate::host::Texts::default();
        if let Some(reads) = table_reads.as_deref_mut()
            && !reads.tables.is_empty()
        {
            reads
                .tables
                .retain(|v| self.tables.get(v.at()).is_some_and(|t| t.mark == epoch));
        }
        in_flight_misses.mark_swept_tables(&self.tables, epoch);
        // A table made once keeps its index; what it held is gone with it.
        let mut lasting = lasting;
        for (i, t) in self.tables[..*tables].iter_mut().enumerate() {
            if t.mark != epoch {
                if t.has_custom_order() {
                    let _ = orders.remove(i);
                }
                *t = Table::new(0);
            }
            lasting += t.storage();
        }
        lasting += (self.funcs[..*funcs].iter())
            .map(|f| bytes_of(&f.more))
            .sum::<isize>();
        *spare = Spare::default();
        let link = |t: &mut Table, next| t.meta = next;
        let kept = 8;
        let tables = free.tables.sweep(&mut self.tables, *tables, link, |i, t| {
            if t.mark == epoch {
                return Found::Alive(super::TABLE_SIZE + t.storage());
            }
            if t.has_custom_order() {
                let _ = orders.remove(i);
            }
            // A small array's storage serves the next table made here, for nothing.
            if t.arr.capacity() > kept {
                spare.keep_array(take(&mut t.arr));
            }
            t.arr.clear();
            if !t.hash.is_empty() {
                spare.keep_hash(take(&mut t.hash));
            }
            if !t.more.is_empty() {
                spare.keep_fields(take(&mut t.more));
            }
            if t.mark == TAKEN {
                *t = Table::new(0);
                return Found::Alive(super::TABLE_SIZE);
            }
            (t.hash_len, t.mark, t.flags) = (0, FREE, 0);
            t.absent.set(0);
            if *stress {
                t.slots.fill(NIL);
            }
            Found::Dead(t.storage())
        });
        let link = |f: &mut Func, next| f.proto = next;
        let funcs = free.funcs.sweep(&mut self.funcs, *funcs, link, |_, f| {
            let lives = f.mark == epoch;
            if !lives && f.mark != FREE && f.proto == super::HOSTED {
                hosted.remove(f.up[0].f() as usize);
            }
            let taken = f.mark == TAKEN;
            if taken || *stress && !lives {
                *f = Func::new(super::call::unset, super::call::spill, 0);
            }
            if taken {
                return Found::Alive(super::FUNC_SIZE);
            }
            if lives {
                f.mark = epoch;
                return Found::Alive(super::FUNC_SIZE + bytes_of(&f.more));
            }
            (f.mark, f.more) = (FREE, Box::default());
            Found::Dead(0)
        });
        cell_marks.resize(self.cells.len(), 0);
        let link = |cell: &mut Value, next| *cell = Value(u64::from(next));
        let cells = free.cells.sweep(&mut self.cells, 1, link, |i, _| {
            let lives = cell_marks[i] == epoch;
            cell_marks[i] = if lives { epoch } else { FREE };
            if lives {
                Found::Alive(super::CELL_SIZE)
            } else {
                Found::Dead(0)
            }
        });
        let users_len = users.len();
        let mut live_opaque_userdata = 0isize;
        let link = |user: &mut User, next| user.meta = next;
        let users = free.users.sweep(users, 1, link, |_, user| {
            if user.mark == epoch {
                live_opaque_userdata += user.opaque_bytes();
                return Found::Alive(user.size());
            }
            if let UserData::Unit(unit, _) = &user.data {
                loads.remove(unit);
            }
            let taken = user.mark == TAKEN;
            *user = User::default();
            if taken {
                return Found::Alive(user.size());
            }
            user.mark = FREE;
            Found::Dead(0)
        });
        *opaque_userdata_bytes = live_opaque_userdata;
        // What a coroutine holds is no part of what the pace of collections follows from: its code's size is not the same
        // everywhere.
        let mut suspended = threads[0].size();
        free.threads.sweep(threads, 1, Thread::link, |i, thread| {
            if thread.mark == epoch {
                thread.guess_counted = false;
                suspended += thread.size();
                return Found::Alive(0);
            }
            let taken = thread.mark == TAKEN;
            thread.release();
            loads.leave(i as u32);
            if let Some(trace) = traces.get_mut(i) {
                *trace = super::trace::Trace::default();
            }
            if taken {
                return Found::Alive(0);
            }
            thread.mark = FREE;
            Found::Dead(0)
        });
        in_flight_misses.prune_dead_threads(threads, epoch);
        if *stress {
            for (places, len) in [
                (&mut free.strs, self.strs.len()),
                (&mut free.tables, self.tables.len()),
                (&mut free.funcs, self.funcs.len()),
                (&mut free.cells, self.cells.len()),
                (&mut free.users, users_len),
                (&mut free.threads, threads.len()),
            ] {
                if len <= UNUSED {
                    places.withdraw(len);
                }
            }
        }
        self.x.account.aside = lasting
            + suspended
            + tables.kept
            + self.measure_rest()
            + vacant(&self.tables, tables.objects, super::TABLE_SIZE)
            + vacant(&self.funcs, funcs.objects, super::FUNC_SIZE)
            + vacant(&self.strs, strings.objects, super::STR_SIZE)
            + vacant(&self.cells, cells.objects, super::CELL_SIZE)
            + vacant(&self.x.users, users.objects, super::USER_SIZE)
            + vacant(&self.x.threads, 0, async_rt::PLACE_SIZE);
        [strings, tables, funcs, cells, users]
            .iter()
            .map(|lives| lives.bytes)
            .sum()
    }

    /// Gives back all that is only there to be used again: the ends of the arenas, stacks, storage of tables.
    #[cold]
    pub(crate) fn give_back(&mut self) {
        let Cold {
            free,
            spare,
            tables,
            funcs,
            constants,
            cell_marks,
            users,
            threads,
            stacks,
            scratch,
            interner,
            orders,
            waitlist,
            in_flight_misses,
            ..
        } = &mut *self.x;
        (*spare, *stacks, *scratch) = (Spare::default(), Vec::new(), Vec::new());
        orders.shrink();
        waitlist.release();
        in_flight_misses.shrink();
        let link = |t: &mut Table, next| t.meta = next;
        free.tables
            .trim(&mut self.tables, *tables, |_, t| t.mark == FREE, link);
        let link = |f: &mut Func, next| f.proto = next;
        free.funcs
            .trim(&mut self.funcs, *funcs, |_, f| f.mark == FREE, link);
        free.strs.trim(
            &mut self.strs,
            *constants,
            |_, s| s.mark == FREE,
            super::string::Str::link,
        );
        interner.shrink(&mut self.strs);
        let link = |cell: &mut Value, next| *cell = Value(u64::from(next));
        free.cells
            .trim(&mut self.cells, 1, |i, _| cell_marks[i] == FREE, link);
        cell_marks.truncate(self.cells.len());
        cell_marks.shrink_to_fit();
        let link = |user: &mut User, next| user.meta = next;
        free.users.trim(users, 1, |_, user| user.mark == FREE, link);
        free.threads
            .trim(threads, 1, |_, thread| thread.mark == FREE, Thread::link);
        let needed = (self.top + super::MARGIN).next_power_of_two().max(1024);
        if self.stack.len() > needed {
            let mut stack = take(&mut self.stack).into_vec();
            stack.truncate(needed);
            self.stack = stack.into();
        }
        self.x.account.aside += self.measure() - self.held();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ephemeron_waitlist_power_of_two_wake_insert_does_not_thrash() {
        let mut waitlist = EphemeronWaitlist::default();
        let mut gray = Vec::new();
        let seed = 0x9e37_79b9_7f4a_7c15;
        let full = 65_536u32;
        let pairs = 8_000u32;
        let value = Value::table(1);
        for i in 0..full {
            waitlist.wait_on(Value::table(10 + i), value, seed);
        }
        let rehashes_before = waitlist.rehashes;
        let buckets_before = waitlist.rehash_buckets;
        for i in 0..pairs {
            waitlist.wake(Value::table(10 + i), seed, &mut gray);
            waitlist.wait_on(Value::table(10 + full + i), value, seed);
        }
        assert_eq!(gray.len(), pairs as usize);
        assert!(
            waitlist.rehashes - rehashes_before <= 2,
            "power-of-two wake+insert loop triggered {} rehashes",
            waitlist.rehashes - rehashes_before
        );
        assert!(
            waitlist.rehash_buckets - buckets_before <= (full as usize) * 8,
            "power-of-two wake+insert scanned {} rehash buckets",
            waitlist.rehash_buckets - buckets_before
        );
    }

    #[test]
    fn ephemeron_waitlist_deduplicates_repeated_value_for_same_key() {
        let mut waitlist = EphemeronWaitlist::default();
        let seed = 42;
        let val = Value::table(1);
        for _ in 0..1030 {
            for k in 0..512u32 {
                waitlist.wait_on(Value::table(10 + k), val, seed);
            }
        }
        assert_eq!(waitlist.node_count, 512);
        assert!(waitlist.size() > 0);
        waitlist.release();
        assert_eq!(waitlist.size(), 0);
    }
}
