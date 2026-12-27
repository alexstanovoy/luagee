//! The interpreter's heap: arenas of objects addressed by index, interned strings, and the memory account.
//!
//! Memory is counted by the interpreter itself (a string's bytes, a table's slots, a stack's values), never asked of
//! the allocator, so the cap means the same on every platform. The collector (in `vm`) marks from the roots and
//! sweeps these arenas; a freed slot's index is reused.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::Arc;

use crate::proto::Proto;
use crate::table::{Table, WeakMode};
use crate::value::{Handle, LOCAL_HANDLE_BYTES, LocalHandle, SLOT_BYTES, SlotVal};
use crate::vm::{Args, LuaError, Vm};
use luagee_core::Fuel;

#[cfg(test)]
mod tests;

/// SipHash-1-3, keyed: table keys hash with a key the script never sees, so it cannot pick keys that collide.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KeyHasher {
    k0: u64,
    k1: u64,
}

macro_rules! sip_round {
    ($v0:ident, $v1:ident, $v2:ident, $v3:ident) => {
        $v0 = $v0.wrapping_add($v1);
        $v1 = $v1.rotate_left(13);
        $v1 ^= $v0;
        $v0 = $v0.rotate_left(32);
        $v2 = $v2.wrapping_add($v3);
        $v3 = $v3.rotate_left(16);
        $v3 ^= $v2;
        $v0 = $v0.wrapping_add($v3);
        $v3 = $v3.rotate_left(21);
        $v3 ^= $v0;
        $v2 = $v2.wrapping_add($v1);
        $v1 = $v1.rotate_left(17);
        $v1 ^= $v2;
        $v2 = $v2.rotate_left(32);
    };
}

impl KeyHasher {
    pub(crate) fn new(key: [u64; 2]) -> KeyHasher {
        KeyHasher {
            k0: key[0],
            k1: key[1],
        }
    }

    /// Hashes a byte string. Keep separate compiled paths for slices and fixed-size keys.
    #[inline(never)]
    pub(crate) fn bytes(&self, data: impl AsRef<[u8]>) -> u64 {
        let data = data.as_ref();
        let mut v0 = self.k0 ^ 0x736f_6d65_7073_6575;
        let mut v1 = self.k1 ^ 0x646f_7261_6e64_6f6d;
        let mut v2 = self.k0 ^ 0x6c79_6765_6e65_7261;
        let mut v3 = self.k1 ^ 0x7465_6462_7974_6573;
        let chunks = data.chunks_exact(8);
        let remainder = chunks.remainder();
        for chunk in chunks {
            let m = u64::from_le_bytes(chunk.try_into().expect("8-byte chunk"));
            v3 ^= m;
            sip_round!(v0, v1, v2, v3);
            v0 ^= m;
        }
        let mut last = (data.len() as u64) << 56;
        for (i, &b) in remainder.iter().enumerate() {
            last |= u64::from(b) << (8 * i);
        }
        v3 ^= last;
        sip_round!(v0, v1, v2, v3);
        v0 ^= last;
        v2 ^= 0xff;
        sip_round!(v0, v1, v2, v3);
        sip_round!(v0, v1, v2, v3);
        sip_round!(v0, v1, v2, v3);
        v0 ^ v1 ^ v2 ^ v3
    }

    /// Exact SipHash-1-3 of the 9-byte tagged word `[tag, word_le[0..8]]`, inlined without loops.
    #[inline]
    pub(crate) fn word(&self, tag: u8, word: u64) -> u64 {
        let mut v0 = self.k0 ^ 0x736f_6d65_7073_6575;
        let mut v1 = self.k1 ^ 0x646f_7261_6e64_6f6d;
        let mut v2 = self.k0 ^ 0x6c79_6765_6e65_7261;
        let mut v3 = self.k1 ^ 0x7465_6462_7974_6573;
        let m0 = u64::from(tag) | (word << 8);
        v3 ^= m0;
        sip_round!(v0, v1, v2, v3);
        v0 ^= m0;
        let last = (9u64 << 56) | (word >> 56);
        v3 ^= last;
        sip_round!(v0, v1, v2, v3);
        v0 ^= last;
        v2 ^= 0xff;
        sip_round!(v0, v1, v2, v3);
        sip_round!(v0, v1, v2, v3);
        sip_round!(v0, v1, v2, v3);
        v0 ^ v1 ^ v2 ^ v3
    }

    /// The hash of a number key; 0 and -0 hash alike, and all NaN bit patterns canonicalize.
    #[inline]
    pub(crate) fn number(&self, n: f64) -> u64 {
        #[cfg(test)]
        tests::note_numeric_hash();
        let bits = if n == 0.0 {
            0.0_f64.to_bits()
        } else if n.is_nan() {
            crate::number::det::CANON_NAN.to_bits()
        } else {
            n.to_bits()
        };
        self.word(1, bits)
    }
}

/// Numeric keys need hashing only after array storage has been ruled out.
enum WriteHash {
    Number(f64),
    Ready(u64),
}

/// Tri-color mark state of an arena slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Color {
    /// Unreached (or resting between collections).
    White,
    /// Reached and queued in `Heap::gray`, awaiting tracing.
    Gray,
    /// Reached and traced (or born live during marking/sweeping with outgoing references handled).
    Black,
}

/// An arena slot.
#[derive(Debug)]
struct Slot<T> {
    object: Option<T>,
    color: Color,
    generation: u32,
}

const _: () =
    assert!(std::mem::size_of::<Slot<crate::vm::ThreadState>>() <= crate::vm::THREAD_BYTES);

#[cold]
#[inline(never)]
fn stale_internal_handle() -> ! {
    panic!("a live internal handle");
}

/// Per-page occupancy and generation-safety metadata kept out of the hot `Arena::pages` lookup slice.
#[derive(Clone, Copy, Debug, Default)]
struct PageMeta {
    objects: u16,
    retired: u16,
    min_generation: u32,
}

/// Objects of one kind, addressed by index across fixed-size pages (`PAGE_SIZE` slots per page)
/// so empty interior pages can be returned to the OS allocator instead of being pinned by a single live tail slot.
///
/// Page 0 is stored inline so lookups of indices `0..PAGE_SIZE` execute a single pointer dereference;
/// full pages `1..` live behind thin 8-byte `Option<Box<[Slot<T>; PAGE_SIZE]>>` pointers with zero inner bounds check.
#[derive(Debug)]
pub(crate) struct Arena<T, const PAGE_SIZE: usize = 128> {
    owner: u64,
    /// Inline page 0 (`0..=PAGE_SIZE` slots; empty `Box<[]>` when reclaimed).
    page0: Box<[Slot<T>]>,
    /// Full pages `1..` stored as thin 8-byte pointers (`None` when empty or currently in `tail_page`).
    full_pages: Vec<Option<Box<[Slot<T>; PAGE_SIZE]>>>,
    /// At most one partially-grown page `p >= 1` (`0 < len < PAGE_SIZE`) when ceiling capped growth.
    tail_page: Option<(u32, Box<[Slot<T>]>)>,
    /// Cold per-page occupancy and generation-floor metadata (`meta.len()` is the logical page count).
    meta: Vec<PageMeta>,
    /// Indices of deallocated interior pages (descending so lowest empty page is reused first).
    free_pages: Vec<u32>,
    /// Free slot indices ready to pop in `insert` (descending within each batch so lowest slot is reused first).
    free: Vec<u32>,
    /// At most one partially-allocated active page (`0 < len < PAGE_SIZE`).
    partial_page: Option<u32>,
    /// Exact sum of `page.len()` across all live pages.
    total_slots: usize,
    /// The objects held.
    objects: usize,
    /// Highest generation seen in any truncated tail page; newly appended pages start above it.
    min_generation: u32,
    /// How far a collection's sweep got in logical slot space: an object made below it is born unmarked, at or above
    /// it (all of the arena while marking, or before the sweep reaches the arena) born marked, so that the sweep
    /// spares it. `usize::MAX` when no collection runs.
    swept: usize,
    /// Exact count of allocated slots remaining at or past `swept` during a collection.
    unswept_slots: usize,
}

impl<T, const PAGE_SIZE: usize> Default for Arena<T, PAGE_SIZE> {
    fn default() -> Self {
        Self::new(0)
    }
}

impl<T, const PAGE_SIZE: usize> Arena<T, PAGE_SIZE> {
    pub(crate) const SHIFT: u32 = PAGE_SIZE.trailing_zeros();
    pub(crate) const PAGE_MASK: usize = PAGE_SIZE - 1;
    const PAGE_HEADER_BYTES: usize = 24;

    pub(crate) fn new(owner: u64) -> Self {
        const {
            assert!(PAGE_SIZE.is_power_of_two() && PAGE_SIZE >= 4);
        }
        Arena {
            owner,
            page0: Box::new([]),
            full_pages: Vec::new(),
            tail_page: None,
            meta: Vec::new(),
            free_pages: Vec::new(),
            free: Vec::new(),
            partial_page: None,
            total_slots: 0,
            objects: 0,
            min_generation: 0,
            swept: usize::MAX,
            unswept_slots: 0,
        }
    }

    #[inline(always)]
    fn slot_ref(&self, idx: usize) -> &Slot<T> {
        if idx < PAGE_SIZE {
            &self.page0[idx]
        } else {
            self.slot_ref_extra(idx)
        }
    }

    #[inline(always)]
    fn slot_ref_extra(&self, idx: usize) -> &Slot<T> {
        let p = (idx >> Self::SHIFT) - 1;
        let o = idx & Self::PAGE_MASK;
        if let Some(page) = self.full_pages[p].as_deref() {
            &page[o]
        } else {
            self.slot_ref_tail(o)
        }
    }

    #[cold]
    #[inline(never)]
    fn slot_ref_tail(&self, o: usize) -> &Slot<T> {
        &self.tail_page.as_ref().expect("live tail page").1[o]
    }

    #[inline(always)]
    fn slot_mut(&mut self, idx: usize) -> &mut Slot<T> {
        if idx < PAGE_SIZE {
            &mut self.page0[idx]
        } else {
            self.slot_mut_extra(idx)
        }
    }

    #[inline(always)]
    fn slot_mut_extra(&mut self, idx: usize) -> &mut Slot<T> {
        let p = (idx >> Self::SHIFT) - 1;
        let o = idx & Self::PAGE_MASK;
        if let Some(page) = self.full_pages[p].as_deref_mut() {
            &mut page[o]
        } else {
            Self::slot_mut_tail(&mut self.tail_page, o)
        }
    }

    #[cold]
    #[inline(never)]
    fn slot_mut_tail(tail_page: &mut Option<(u32, Box<[Slot<T>]>)>, o: usize) -> &mut Slot<T> {
        &mut tail_page.as_mut().expect("live tail page").1[o]
    }

    #[inline(always)]
    fn try_slot_ref(&self, idx: usize) -> Option<&Slot<T>> {
        if idx < PAGE_SIZE {
            self.page0.get(idx)
        } else {
            let p = idx >> Self::SHIFT;
            let o = idx & Self::PAGE_MASK;
            if let Some(Some(page)) = self.full_pages.get(p - 1) {
                Some(&page[o])
            } else if let Some((tp, ref slice)) = self.tail_page
                && tp as usize == p
            {
                slice.get(o)
            } else {
                None
            }
        }
    }

    #[inline(always)]
    fn try_slot_mut(&mut self, idx: usize) -> Option<&mut Slot<T>> {
        if idx < PAGE_SIZE {
            self.page0.get_mut(idx)
        } else {
            let p = idx >> Self::SHIFT;
            let o = idx & Self::PAGE_MASK;
            if let Some(Some(page)) = self.full_pages.get_mut(p - 1) {
                Some(&mut page[o])
            } else if let Some((tp, ref mut slice)) = self.tail_page
                && tp as usize == p
            {
                slice.get_mut(o)
            } else {
                None
            }
        }
    }

    #[inline]
    fn page_len(&self, p: usize) -> usize {
        if p == 0 {
            self.page0.len()
        } else if self.full_pages[p - 1].is_some() {
            PAGE_SIZE
        } else if let Some((tp, ref slice)) = self.tail_page
            && tp as usize == p
        {
            slice.len()
        } else {
            0
        }
    }

    #[inline]
    fn page_slice(&self, p: usize) -> &[Slot<T>] {
        if p == 0 {
            &self.page0
        } else if let Some(page) = self.full_pages[p - 1].as_deref() {
            page
        } else if let Some((tp, ref slice)) = self.tail_page
            && tp as usize == p
        {
            slice
        } else {
            &[]
        }
    }

    #[inline]
    fn page_slice_mut(&mut self, p: usize) -> &mut [Slot<T>] {
        if p == 0 {
            &mut self.page0
        } else if let Some(page) = self.full_pages[p - 1].as_deref_mut() {
            page
        } else if let Some((tp, ref mut slice)) = self.tail_page
            && tp as usize == p
        {
            slice
        } else {
            &mut []
        }
    }

    fn make_empty_slots(len: usize, min_generation: u32) -> Box<[Slot<T>]> {
        let mut v = Vec::with_capacity(len);
        for _ in 0..len {
            v.push(Slot {
                object: None,
                color: Color::White,
                generation: min_generation,
            });
        }
        v.into_boxed_slice()
    }

    fn make_full_page(min_generation: u32) -> Box<[Slot<T>; PAGE_SIZE]> {
        Self::make_empty_slots(PAGE_SIZE, min_generation)
            .try_into()
            .ok()
            .expect("full page has exact PAGE_SIZE slots")
    }

    fn grow_page(&mut self, p: usize, growth: usize) {
        let base = p << Self::SHIFT;
        let old_len = self.page_len(p);
        let new_len = old_len + growth;
        let min_gen = self.meta[p].min_generation;
        if p == 0 {
            if old_len == 0 {
                self.page0 = Self::make_empty_slots(new_len, min_gen);
            } else {
                let old = std::mem::replace(&mut self.page0, Box::new([]));
                let mut vec = old.into_vec();
                vec.reserve_exact(growth);
                for _ in 0..growth {
                    vec.push(Slot {
                        object: None,
                        color: Color::White,
                        generation: min_gen,
                    });
                }
                self.page0 = vec.into_boxed_slice();
            }
        } else if old_len == 0 {
            if new_len == PAGE_SIZE {
                self.full_pages[p - 1] = Some(Self::make_full_page(min_gen));
            } else {
                debug_assert!(self.tail_page.is_none());
                self.tail_page = Some((p as u32, Self::make_empty_slots(new_len, min_gen)));
            }
        } else {
            let (tp, old) = self
                .tail_page
                .take()
                .expect("partial page lives in tail_page");
            debug_assert_eq!(tp as usize, p);
            let mut vec = old.into_vec();
            vec.reserve_exact(growth);
            for _ in 0..growth {
                vec.push(Slot {
                    object: None,
                    color: Color::White,
                    generation: min_gen,
                });
            }
            let boxed = vec.into_boxed_slice();
            if new_len == PAGE_SIZE {
                self.full_pages[p - 1] = Some(
                    boxed
                        .try_into()
                        .ok()
                        .expect("promoted tail page has exact PAGE_SIZE slots"),
                );
            } else {
                self.tail_page = Some((tp, boxed));
            }
        }
        self.total_slots += growth;
        self.partial_page = (new_len < PAGE_SIZE).then_some(p as u32);
        if self.swept != usize::MAX && base + old_len >= self.swept {
            self.unswept_slots += growth;
        }
        if self.free.capacity() < self.free.len() + growth {
            self.free.reserve_exact(growth);
        }
        for idx in (base + old_len..base + new_len).rev() {
            self.free
                .push(u32::try_from(idx).expect("an arena holds fewer than 2^32 objects"));
        }
    }

    fn append_page_slot(&mut self) -> usize {
        if self.meta.is_empty() {
            self.meta.reserve_exact(1);
        }
        let p = self.meta.len();
        self.meta.push(PageMeta {
            objects: 0,
            retired: 0,
            min_generation: self.min_generation,
        });
        if p >= 1 {
            self.full_pages.push(None);
        }
        p
    }

    /// Fallback growth when `insert` is called directly without `reserve` (e.g. startup `main` thread).
    #[cold]
    #[inline(never)]
    fn alloc_fallback_slot(&mut self) -> u32 {
        if let Some(p) = self.partial_page {
            let p = p as usize;
            let old_len = self.page_len(p);
            let growth = old_len.min(PAGE_SIZE - old_len).max(1);
            self.grow_page(p, growth);
        } else if let Some(p) = self.free_pages.pop() {
            self.grow_page(p as usize, PAGE_SIZE);
        } else {
            let first = self.meta.is_empty();
            let p = self.append_page_slot();
            let growth = if first { 4 } else { PAGE_SIZE };
            self.grow_page(p, growth);
        }
        self.free.pop().expect("fallback growth pushed free slots")
    }

    /// Stores an object.
    #[inline(always)]
    pub(crate) fn insert(&mut self, object: T) -> LocalHandle {
        self.objects += 1;
        let idx = match self.free.pop() {
            Some(i) => i,
            None => self.alloc_fallback_slot(),
        };
        let i = idx as usize;
        let p = i >> Self::SHIFT;
        let swept = self.swept;
        let slot = self.slot_mut(i);
        let generation = slot.generation + 1;
        *slot = Slot {
            object: Some(object),
            color: if i >= swept {
                Color::Black
            } else {
                Color::White
            },
            generation,
        };
        self.meta[p].objects += 1;
        LocalHandle::new(generation, idx)
    }

    /// Whether the next `insert` can reuse an already-allocated free slot without growing any page.
    #[inline(always)]
    pub(crate) fn has_free_slot(&self) -> bool {
        !self.free.is_empty()
    }

    /// Makes room for the next `insert` before anything is allocated, for every arena alike: counts the new object's
    /// `reserve_bytes` in `memory` and `gc_alloc`, and checks only the true physical increase (`extra + growth * slot`)
    /// against `ceiling - total_memory` so already-counted empty arena slots are never double-counted.
    ///
    /// Page 0 grows geometrically (`4 -> 8 -> ... -> PAGE_SIZE`); subsequent pages allocate one `PAGE_SIZE` chunk at a
    /// time (or fewer slots near `ceiling`) with zero relocation of existing pages. When a partial page's growth is
    /// capped below doubling, the copy of its existing slots is paid first:
    /// `1 + copied / (SLOT_BYTES * VALUES_PER_FUEL)`. When even one slot does not fit, or the fuel does not pay,
    /// nothing is allocated, counted or spent beyond the fuel.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reserve(
        &mut self,
        memory: &mut usize,
        gc_alloc: &mut usize,
        total_memory: usize,
        ceiling: usize,
        reserve_bytes: usize,
        slot: usize,
        fuel: &mut Fuel,
    ) -> Result<(), LuaError> {
        let extra = reserve_bytes.saturating_sub(slot);
        let room = ceiling
            .checked_sub(total_memory)
            .and_then(|room| room.checked_sub(extra))
            .ok_or(LuaError::Limit(crate::Limit::Memory))?;
        if self.free.is_empty() {
            let (partial, existing_len, wanted, header_extra) = if let Some(p) = self.partial_page {
                let p = p as usize;
                let len = self.page_len(p);
                (Some(p), len, len.min(PAGE_SIZE - len), 0usize)
            } else if !self.free_pages.is_empty() {
                (None, 0, PAGE_SIZE, 0usize)
            } else {
                let first = self.meta.is_empty();
                let wanted = if first { 4 } else { PAGE_SIZE };
                let header_extra = if first {
                    Self::PAGE_HEADER_BYTES
                } else if self.meta.len() == self.meta.capacity() {
                    self.meta
                        .capacity()
                        .max(1)
                        .saturating_mul(Self::PAGE_HEADER_BYTES)
                } else {
                    0
                };
                (None, 0, wanted, header_extra)
            };
            let room_after_hdr = room
                .checked_sub(header_extra)
                .ok_or(LuaError::Limit(crate::Limit::Memory))?;
            let free_cap = self.free.capacity();
            let cost_for = |n: usize| -> usize {
                let free_add = n.saturating_sub(free_cap).saturating_mul(4);
                n.saturating_mul(slot).saturating_add(free_add)
            };
            let max_fit = if cost_for(1) > room_after_hdr {
                0
            } else {
                let mut hi = wanted.min(room_after_hdr / slot);
                while hi > 0 && cost_for(hi) > room_after_hdr {
                    hi -= 1;
                }
                hi
            };
            let growth = if max_fit >= wanted {
                wanted
            } else if max_fit == 0 {
                0
            } else {
                // Leave half the remaining headroom for sibling arenas so multi-arena workloads
                // do not starve another arena near the ceiling.
                let shared = (room_after_hdr / 2) / (slot + 4);
                if shared > 0 {
                    shared.min(max_fit)
                } else {
                    max_fit
                }
            };
            if growth == 0 {
                return Err(LuaError::Limit(crate::Limit::Memory));
            }
            if existing_len > 0 && growth < wanted {
                let copied = existing_len
                    .checked_mul(slot)
                    .ok_or(LuaError::Limit(crate::Limit::Memory))?;
                fuel.spend(1 + (copied / (SLOT_BYTES * crate::vm::VALUES_PER_FUEL)) as u64)
                    .map_err(LuaError::Limit)?;
            }
            let target_page = if let Some(p) = partial {
                p
            } else if let Some(p) = self.free_pages.pop() {
                p as usize
            } else {
                self.append_page_slot()
            };
            self.grow_page(target_page, growth);
        }
        *memory = memory.saturating_add(reserve_bytes);
        *gc_alloc = gc_alloc.saturating_add(reserve_bytes);
        Ok(())
    }

    /// A live handle at a trusted slot index (the intern index is maintained with the arena).
    #[inline]
    pub(crate) fn id_at(&self, index: u32) -> LocalHandle {
        let slot = self.slot_ref(index as usize);
        LocalHandle::new(slot.generation, index)
    }

    /// Whether a slot at `index` is condemned: unmarked (`White`) at or past the sweep cursor during `Phase::Sweeping`.
    /// Its children in earlier-swept arenas (or earlier slots of this arena) may already have been freed, so host
    /// handles must treat it as already collected.
    #[inline]
    fn is_condemned(swept: usize, index: usize, color: Color, phase: Phase) -> bool {
        phase == Phase::Sweeping && index >= swept && color == Color::White
    }

    /// Whether an internal live handle is condemned during `Phase::Sweeping`.
    #[inline]
    pub(crate) fn is_condemned_local(&self, id: LocalHandle, phase: Phase) -> bool {
        let index = id.index() as usize;
        Self::is_condemned(self.swept, index, self.slot_ref(index).color, phase)
    }

    /// Immediately frees a condemned slot before sweep reaches it (retiring exhausted generations) and returns its
    /// evicted object. Sweep will later visit the empty `White` slot as a no-op.
    pub(crate) fn evict_condemned(&mut self, id: LocalHandle) -> T {
        let index = id.index() as usize;
        let p = index >> Self::SHIFT;
        debug_assert!(index >= self.swept);
        let (object, gen_val) = {
            let slot = self.slot_mut(index);
            debug_assert_eq!(slot.generation, id.generation());
            debug_assert_eq!(slot.color, Color::White);
            (
                slot.object.take().expect("condemned slot holds object"),
                slot.generation,
            )
        };
        self.objects -= 1;
        self.meta[p].objects -= 1;
        if gen_val < u32::MAX {
            self.free.push(index as u32);
        } else {
            self.meta[p].retired += 1;
        }
        object
    }

    pub(crate) fn try_get(&self, id: Handle, phase: Phase) -> Option<&T> {
        (id.owner == self.owner).then_some(())?;
        let index = id.index() as usize;
        let slot = self.try_slot_ref(index)?;
        (slot.generation == id.generation()).then_some(())?;
        if Self::is_condemned(self.swept, index, slot.color, phase) {
            return None;
        }
        slot.object.as_ref()
    }

    pub(crate) fn try_get_mut(&mut self, id: Handle, phase: Phase) -> Option<&mut T> {
        (id.owner == self.owner).then_some(())?;
        let index = id.index() as usize;
        let swept = self.swept;
        let slot = self.try_slot_mut(index)?;
        (slot.generation == id.generation()).then_some(())?;
        if Self::is_condemned(swept, index, slot.color, phase) {
            return None;
        }
        slot.object.as_mut()
    }

    #[inline(always)]
    pub(crate) fn get(&self, id: LocalHandle) -> &T {
        let slot = self.slot_ref(id.index() as usize);
        if slot.generation != id.generation() {
            stale_internal_handle();
        }
        match slot.object.as_ref() {
            Some(object) => object,
            None => stale_internal_handle(),
        }
    }

    #[inline(always)]
    pub(crate) fn get_mut(&mut self, id: LocalHandle) -> &mut T {
        let slot = self.slot_mut(id.index() as usize);
        if slot.generation != id.generation() {
            stale_internal_handle();
        }
        match slot.object.as_mut() {
            Some(object) => object,
            None => stale_internal_handle(),
        }
    }

    /// Whether an internal live handle has been reached (`Gray` or `Black`).
    #[inline]
    pub(crate) fn is_marked(&self, id: LocalHandle) -> bool {
        let slot = self.slot_ref(id.index() as usize);
        if slot.generation != id.generation() {
            stale_internal_handle();
        }
        slot.color != Color::White
    }

    /// Whether an internal live handle is fully traced (`Black`).
    #[inline]
    pub(crate) fn is_black(&self, id: LocalHandle) -> bool {
        let slot = self.slot_ref(id.index() as usize);
        if slot.generation != id.generation() {
            stale_internal_handle();
        }
        slot.color == Color::Black
    }

    /// Transitions `White -> Gray`; returns true only on that transition so each object enters `Heap::gray` at most once.
    #[inline]
    pub(crate) fn mark_gray(&mut self, id: LocalHandle) -> bool {
        let slot = self.slot_mut(id.index() as usize);
        if slot.generation != id.generation() {
            stale_internal_handle();
        }
        if slot.color == Color::White {
            slot.color = Color::Gray;
            true
        } else {
            false
        }
    }

    /// Transitions an internal live handle to `Gray` even if it was already `Black`, returning true when it was not
    /// already `Gray`. Used when an already-black object (a switched coroutine or newly-born function) needs tracing.
    #[inline]
    pub(crate) fn force_gray(&mut self, id: LocalHandle) -> bool {
        let slot = self.slot_mut(id.index() as usize);
        if slot.generation != id.generation() {
            stale_internal_handle();
        }
        std::mem::replace(&mut slot.color, Color::Gray) != Color::Gray
    }

    /// Transitions an internal live handle to `Black`; true when it was not `Black` yet.
    #[inline]
    pub(crate) fn mark_black(&mut self, id: LocalHandle) -> bool {
        let slot = self.slot_mut(id.index() as usize);
        if slot.generation != id.generation() {
            stale_internal_handle();
        }
        std::mem::replace(&mut slot.color, Color::Black) != Color::Black
    }

    /// Revives an interned string without changing its generation.
    pub(crate) fn keep(&mut self, id: LocalHandle) {
        let index = id.index() as usize;
        if index >= self.swept {
            self.slot_mut(index).color = Color::Black;
        }
    }

    /// A collection starts: from now on, objects are born marked until the sweep passes them.
    pub(crate) fn begin_collection(&mut self) {
        self.swept = 0;
        self.unswept_slots = self.total_slots;
    }

    /// Aborts an in-progress `Phase::Marking` cycle without sweeping any objects, resetting all marks to `White`.
    pub(crate) fn abort_marking(&mut self) {
        for slot in self.page0.iter_mut() {
            slot.color = Color::White;
        }
        for page in self.full_pages.iter_mut().flatten() {
            for slot in page.iter_mut() {
                slot.color = Color::White;
            }
        }
        if let Some((_, ref mut slice)) = self.tail_page {
            for slot in slice.iter_mut() {
                slot.color = Color::White;
            }
        }
        self.swept = usize::MAX;
        self.unswept_slots = 0;
    }

    /// Sweeps up to `budget` allocated slots on from where the sweep got: frees each unmarked object (handing it to
    /// `freed`) and unmarks the rest. Returns the counted bytes (by `size`) of the objects kept, the slots walked, and
    /// the number of objects freed.
    pub(crate) fn sweep(
        &mut self,
        budget: usize,
        size: impl Fn(&T) -> usize,
        freed: impl FnMut(u32, T),
    ) -> (usize, usize, usize) {
        self.sweep_indexed(budget, |_, object| size(object), freed)
    }

    /// As [`sweep`](Self::sweep), passing each kept slot's arena index to `size`.
    pub(crate) fn sweep_indexed(
        &mut self,
        budget: usize,
        size: impl Fn(usize, &T) -> usize,
        mut freed: impl FnMut(u32, T),
    ) -> (usize, usize, usize) {
        assert_ne!(
            self.swept,
            usize::MAX,
            "a sweep runs only during a collection"
        );
        let mut cursor = self.swept;
        let mut walked = 0usize;
        let mut kept = 0usize;
        let mut freed_count = 0usize;
        let free_start = self.free.len();
        let total_pages = self.meta.len();
        while walked < budget {
            let p = cursor >> Self::SHIFT;
            if p >= total_pages {
                break;
            }
            let page_len = self.page_len(p);
            let o = cursor & Self::PAGE_MASK;
            if o >= page_len {
                cursor = (p + 1) << Self::SHIFT;
                continue;
            }
            let end_o = page_len.min(o.saturating_add(budget - walked));
            let mut page_freed = 0u16;
            let mut page_retired = 0u16;
            let page: &mut [Slot<T>] = if p == 0 {
                &mut self.page0
            } else if let Some(full) = self.full_pages[p - 1].as_deref_mut() {
                full
            } else {
                &mut self.tail_page.as_mut().expect("tail page").1
            };
            for (delta_o, slot) in page[o..end_o].iter_mut().enumerate() {
                let idx = (p << Self::SHIFT) | (o + delta_o);
                debug_assert_ne!(
                    slot.color,
                    Color::Gray,
                    "marking finishes with no gray objects before sweeping"
                );
                if std::mem::replace(&mut slot.color, Color::White) != Color::White {
                    kept += slot.object.as_ref().map_or(0, |object| size(idx, object));
                } else if let Some(object) = slot.object.take() {
                    self.objects -= 1;
                    page_freed += 1;
                    freed_count += 1;
                    // Retire exhausted generations; a stale handle must never become valid again.
                    if slot.generation < u32::MAX {
                        self.free.push(idx as u32);
                    } else {
                        page_retired += 1;
                    }
                    freed(idx as u32, object);
                }
            }
            self.meta[p].objects -= page_freed;
            self.meta[p].retired += page_retired;
            let step = end_o - o;
            walked += step;
            cursor = if end_o == page_len {
                (p + 1) << Self::SHIFT
            } else {
                (p << Self::SHIFT) | end_o
            };
        }
        // Reverse newly freed indices so lowest slots are popped first.
        self.free[free_start..].reverse();
        self.swept = cursor;
        self.unswept_slots = self.unswept_slots.saturating_sub(walked);
        (kept, walked, freed_count)
    }

    /// The objects held.
    #[cfg(test)]
    pub(crate) fn live(&self) -> usize {
        self.objects
    }

    /// Total allocated slot count across all live pages.
    #[cfg(test)]
    pub(crate) fn slot_capacity(&self) -> usize {
        self.total_slots
    }

    /// The allocated slots the sweep has yet to walk.
    pub(crate) fn unswept(&self) -> usize {
        self.unswept_slots
    }

    /// Whether the sweep has walked every allocated slot.
    pub(crate) fn is_swept(&self) -> bool {
        self.unswept_slots == 0
    }

    /// Whether this arena's sweep has finished (or no collection is running).
    #[inline]
    pub(crate) fn is_sweep_done(&self) -> bool {
        self.swept == usize::MAX
    }

    /// The current sweep cursor (`usize::MAX` when this arena is already swept or no collection runs).
    #[inline]
    pub(crate) fn swept_cursor(&self) -> usize {
        self.swept
    }

    fn page0_trim_target(&self) -> Option<usize> {
        if self.meta.len() != 1 {
            return None;
        }
        let page = &self.page0;
        if page.len() <= 4 {
            return None;
        }
        let used = page
            .iter()
            .rposition(|s| s.object.is_some() || s.generation == u32::MAX)
            .map_or(0, |i| i + 1);
        let target = used.next_power_of_two().max(4);
        (target < page.len()).then_some(target)
    }

    /// Count of slots across empty pages eligible for reclamation (keeping a small page 0 when `keep_first_small`).
    pub(crate) fn reclaimable_empty_slots(&self, keep_first_small: bool) -> usize {
        let mut slots = 0usize;
        for p in 0..self.meta.len() {
            let len = self.page_len(p);
            if len == 0 || self.meta[p].objects != 0 || self.meta[p].retired != 0 {
                continue;
            }
            if keep_first_small && p == 0 && len <= 64 {
                continue;
            }
            slots += len;
        }
        if !keep_first_small
            && slots == 0
            && let Some(target) = self.page0_trim_target()
        {
            slots += self.page0.len() - target;
        }
        slots
    }

    /// Count of unused capacity entries in the free list beyond the arena's current slot count.
    pub(crate) fn excess_free_capacity(&self) -> usize {
        self.free.capacity().saturating_sub(self.total_slots)
    }

    /// Work required to reclaim empty pages and oversized free/page vectors, or `None` if nothing can be reclaimed.
    pub(crate) fn reclaim_work(&self, aggressive: bool) -> Option<usize> {
        let empty_slots = self.reclaimable_empty_slots(!aggressive);
        let free_reclaim = if aggressive {
            self.free.capacity() > self.total_slots
        } else {
            self.free.capacity() > 64 && self.free.len().saturating_mul(4) <= self.free.capacity()
        };
        if empty_slots > 0 {
            Some(self.meta.len().saturating_add(self.free.len()).max(1))
        } else if free_reclaim {
            Some(self.free.len().max(1))
        } else {
            None
        }
    }

    /// Drops empty pages (both interior and trailing) back to the OS allocator and compacts `free`/`meta`,
    /// preserving handle generation safety across future re-allocations.
    pub(crate) fn reclaim_empty_pages(&mut self, aggressive: bool) {
        let keep_first_small = !aggressive;
        let mut dropped_any = false;
        for p in 0..self.meta.len() {
            let len = self.page_len(p);
            if len == 0 || self.meta[p].objects != 0 || self.meta[p].retired != 0 {
                continue;
            }
            if keep_first_small && p == 0 && len <= 64 {
                continue;
            }
            let mut max_gen = self.meta[p].min_generation;
            for slot in self.page_slice(p) {
                max_gen = max_gen.max(slot.generation);
            }
            self.meta[p].min_generation = max_gen;
            self.total_slots -= len;
            if p == 0 {
                self.page0 = Box::new([]);
            } else if self.full_pages[p - 1].is_some() {
                self.full_pages[p - 1] = None;
            } else {
                debug_assert!(matches!(self.tail_page, Some((tp, _)) if tp as usize == p));
                self.tail_page = None;
            }
            if self.partial_page == Some(p as u32) {
                self.partial_page = None;
            }
            dropped_any = true;
        }
        if dropped_any {
            let page0_empty = self.page0.is_empty();
            let full_pages = &self.full_pages;
            let tail_p = self.tail_page.as_ref().map(|(tp, _)| *tp as usize);
            self.free.retain(|&idx| {
                let p = (idx as usize) >> Self::SHIFT;
                if p == 0 {
                    !page0_empty
                } else {
                    full_pages[p - 1].is_some() || tail_p == Some(p)
                }
            });
            while !self.meta.is_empty() && self.page_len(self.meta.len() - 1) == 0 {
                let p = self.meta.len() - 1;
                let meta = self.meta.pop().expect("non-empty meta");
                self.min_generation = self.min_generation.max(meta.min_generation);
                if p >= 1 {
                    self.full_pages.pop();
                }
            }
            self.free_pages.clear();
            for p in (0..self.meta.len()).rev() {
                if self.page_len(p) == 0 {
                    self.free_pages.push(p as u32);
                }
            }
            if self.meta.capacity() > 64
                && self.meta.len().saturating_mul(4) <= self.meta.capacity()
            {
                let target = compact_capacity(self.meta.len());
                let mut compact_meta = Vec::with_capacity(target);
                compact_meta.append(&mut self.meta);
                self.meta = compact_meta;
                let mut compact_full = Vec::with_capacity(target.saturating_sub(1));
                compact_full.append(&mut self.full_pages);
                self.full_pages = compact_full;
            }
            if self.free_pages.capacity() > 64
                && self.free_pages.len().saturating_mul(4) <= self.free_pages.capacity()
            {
                let mut compact = Vec::with_capacity(compact_capacity(self.free_pages.len()));
                compact.extend_from_slice(&self.free_pages);
                self.free_pages = compact;
            }
        }
        if aggressive && let Some(target) = self.page0_trim_target() {
            let old_len = self.page0.len();
            let mut max_gen = self.meta[0].min_generation;
            for slot in &self.page0[target..] {
                max_gen = max_gen.max(slot.generation);
            }
            self.meta[0].min_generation = max_gen;
            let old = std::mem::replace(&mut self.page0, Box::new([]));
            let mut vec = old.into_vec();
            vec.truncate(target);
            vec.shrink_to_fit();
            self.page0 = vec.into_boxed_slice();
            self.total_slots -= old_len - target;
            self.partial_page = (target < PAGE_SIZE).then_some(0);
            self.free.retain(|&idx| (idx as usize) < target);
        }
        let shrink_free = if aggressive {
            self.free.capacity() > self.total_slots
        } else {
            self.free.capacity() > 64 && self.free.len().saturating_mul(4) <= self.free.capacity()
        };
        if shrink_free {
            let target = if aggressive {
                self.total_slots.max(self.free.len())
            } else {
                compact_capacity(self.free.len())
            };
            let mut compact = Vec::with_capacity(target);
            compact.extend_from_slice(&self.free);
            self.free = compact;
        }
    }

    /// Reclaims empty pages and oversized free-list capacity, preserving handle generation safety.
    pub(crate) fn shrink(&mut self) {
        self.reclaim_empty_pages(false);
    }

    /// Ends the arena's sweep without adding reusable empty slots to live memory.
    pub(crate) fn finish_sweep(&mut self) {
        self.swept = usize::MAX;
        self.unswept_slots = 0;
    }

    /// Ends the arena's sweep; returns the counted bytes of the arena's own storage: `empty_slot` for each slot that
    /// holds nothing, and the free list/page directory.
    ///
    /// The slot size is a counted constant rather than `size_of`, so that the count is the same on every platform.
    #[cfg(test)]
    pub(crate) fn end_sweep(&mut self, empty_slot: usize) -> usize {
        self.swept = usize::MAX;
        self.unswept_slots = 0;
        self.storage_bytes(empty_slot)
    }

    #[inline]
    pub(crate) fn storage_bytes(&self, empty_slot: usize) -> usize {
        (self.total_slots - self.objects) * empty_slot
            + self.free.capacity() * 4
            + self.meta.capacity() * Self::PAGE_HEADER_BYTES
            + self.free_pages.capacity() * 4
    }

    /// Visits every occupied slot with its arena index (used when re-keying hashes).
    pub(crate) fn for_each_mut(&mut self, mut f: impl FnMut(u32, &mut T)) {
        for (o, slot) in self.page0.iter_mut().enumerate() {
            if let Some(object) = slot.object.as_mut() {
                f(o as u32, object);
            }
        }
        for (i, full) in self.full_pages.iter_mut().enumerate() {
            if let Some(page) = full.as_deref_mut() {
                let base = (i + 1) << Self::SHIFT;
                for (o, slot) in page.iter_mut().enumerate() {
                    if let Some(object) = slot.object.as_mut() {
                        f((base | o) as u32, object);
                    }
                }
            }
        }
        if let Some((tp, ref mut slice)) = self.tail_page {
            let base = (tp as usize) << Self::SHIFT;
            for (o, slot) in slice.iter_mut().enumerate() {
                if let Some(object) = slot.object.as_mut() {
                    f((base | o) as u32, object);
                }
            }
        }
    }
}

fn compact_capacity(len: usize) -> usize {
    if len == 0 {
        0
    } else {
        len.next_power_of_two().max(4)
    }
}

/// Where a string's run in the index starts.
#[inline]
fn home(hash: u64) -> usize {
    (hash & 0xffff_ffff) as usize
}

/// An interned string.
#[derive(Debug)]
pub(crate) struct LuaString {
    /// Shared, so a library function can hold a string's bytes while the heap changes, without copying them.
    pub(crate) bytes: Arc<[u8]>,
    pub(crate) hash: u64,
}

/// A host function's body.
pub type HostFn = dyn Fn(&mut Vm, Args) -> Result<usize, LuaError> + Send + Sync;

/// A standard-library builtin that can suspend and resume across Lua callbacks via VM continuation frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResumableBuiltin {
    Pcall,
    Xpcall,
    Tostring,
    TableSort,
    TableForeach,
    TableForeachi,
    TableMove,
    StringGsub,
}

/// A native function: a builtin, a resumable builtin, or the host's.
/// Leaf standard-library builtins that `run_hot_loop` can evaluate inline for direct scalar arguments,
/// falling back to the paired slow-path `Native` function on coercions, wrong arity, or limit boundaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FastBuiltin {
    BitToBit,
    BitBnot,
    BitBand,
    BitBor,
    BitBxor,
    BitLshift,
    BitRshift,
    BitArshift,
    BitRol,
    BitRor,
    BitBswap,
    StringByte,
    StringLen,
    MathAbs,
    MathFloor,
    MathCeil,
    MathSqrt,
    MathMin,
    MathMax,
    MathSin,
    MathCos,
    MathRad,
    MathDeg,
}

#[derive(Clone)]
pub(crate) enum NativeFn {
    Builtin(fn(&mut Vm, Args) -> Result<usize, LuaError>),
    Fast(FastBuiltin, fn(&mut Vm, Args) -> Result<usize, LuaError>),
    Resumable(ResumableBuiltin),
    Host(Arc<HostFn>),
}

impl std::fmt::Debug for NativeFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("native")
    }
}

/// Shared upvalue cells of a Lua closure.
/// Up to two upvalues live inline inside [`Function`] without a separate heap allocation.
#[derive(Clone, Debug)]
pub(crate) enum LuaUpvalues {
    Empty,
    One(SlotVal),
    Two([SlotVal; 2]),
    Heap(Box<[SlotVal]>),
}

impl LuaUpvalues {
    #[inline(always)]
    pub(crate) fn as_slice(&self) -> &[SlotVal] {
        match self {
            LuaUpvalues::Empty => &[],
            LuaUpvalues::One(v) => std::slice::from_ref(v),
            LuaUpvalues::Two(vs) => vs,
            LuaUpvalues::Heap(vs) => vs,
        }
    }

    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.as_slice().len()
    }

    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        matches!(self, LuaUpvalues::Empty)
    }

    #[inline(always)]
    pub(crate) fn get(&self, index: usize) -> Option<&SlotVal> {
        self.as_slice().get(index)
    }

    /// Out-of-line counted bytes beyond [`FUNCTION_SIZE`].
    #[inline(always)]
    pub(crate) const fn extra_bytes(count: usize) -> usize {
        if count <= 2 { 0 } else { count * SLOT_BYTES }
    }
}

/// A function object.
#[derive(Debug)]
pub(crate) enum Function {
    Lua {
        proto: Arc<Proto>,
        upvalues: LuaUpvalues,
        env: LocalHandle,
    },
    Native {
        function: NativeFn,
        upvalues: Box<[SlotVal]>,
    },
}

impl Function {
    /// The counted bytes of a function object.
    pub(crate) fn bytes(&self) -> usize {
        FUNCTION_SIZE
            + match self {
                Function::Lua { upvalues, .. } => LuaUpvalues::extra_bytes(upvalues.len()),
                Function::Native { upvalues, .. } => upvalues.len() * SLOT_BYTES,
            }
    }
}

/// Sentinel index indicating the absence of a link in the intrusive unfinalized-userdata list.
pub(crate) const NO_LINK: u32 = u32::MAX;

/// A userdata object.
pub(crate) struct Userdata {
    pub(crate) bytes: usize,
    pub(crate) data: Box<dyn Any + Send>,
    pub(crate) metatable: Option<LocalHandle>,
    pub(crate) env: Option<LocalHandle>,
    /// Previous (newer) slot index in `Heap`'s intrusive unfinalized-userdata list, or [`NO_LINK`].
    pub(crate) prev: u32,
    /// Next (older) slot index in `Heap`'s intrusive unfinalized-userdata list, or [`NO_LINK`].
    pub(crate) next: u32,
    /// Creation rank. Live ranks are compacted together before the allocation counter wraps.
    created_seq: u32,
}

impl Userdata {
    /// A separated object is no longer on the intrusive list. Its previous link points to itself,
    /// which cannot occur on the list and uses no extra space in an arena slot.
    fn is_finalized(&self, index: u32) -> bool {
        self.prev == index
    }
}

impl std::fmt::Debug for Userdata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("userdata")
    }
}

/// The heap.
pub(crate) struct Heap {
    pub(crate) strings: Arena<LuaString>,
    /// Open addressing over `strings` by content, linear probing: 0 is empty, else the low 32 bits of the string's
    /// hash above its id + 1 (the hash, so that an entry can move without looking at its string).
    intern: Vec<u64>,
    interned: usize,
    pub(crate) tables: Arena<Table>,
    pub(crate) functions: Arena<Function>,
    pub(crate) userdata: Arena<Userdata>,
    pub(crate) cells: Arena<SlotVal>,
    pub(crate) threads: Arena<crate::vm::ThreadState, 64>,
    pub(crate) hasher: KeyHasher,
    /// Live/allocated object bytes plus intern, stacks, protos, and auxiliary buffers (excluding reusable empty arena slots).
    pub(crate) memory: usize,
    /// Cached sum of `storage_bytes` across all six arenas (kept in lockstep with arena mutations for O(1) `total_memory`).
    pub(crate) arena_slack_bytes: usize,
    /// Bytes allocated since the end of the last completed collection (paces automatic GC, including free-slot reuse).
    pub(crate) gc_alloc: usize,
    /// Slot bytes freed by `Arena::sweep` during an active `Phase::Sweeping` before `gc_end_sweep` recounts `memory`.
    pub(crate) swept_freed_slots: usize,
    /// Transient scratch bytes reserved by active native operations, deducted from `ceiling()`.
    pub(crate) transient: usize,
    /// The cap on `memory`.
    pub(crate) cap: usize,
    /// Set when `set_limits` lowers `cap` so fixed-slot reuse fast paths re-verify `total_memory() <= ceiling()`.
    pub(crate) ceiling_dirty: bool,
    /// Where the collector is.
    pub(crate) phase: Phase,
    /// The collector's worklist: values reached but not traced yet.
    pub(crate) gray: Gray,
    /// Weak tables discovered during `Phase::Marking`, split by traced mode in deterministic discovery order.
    pub(crate) weak: WeakLists,
    /// Set during `Phase::Marking` if a weak table, metatable, or `__mode` field is mutated so `gc_end_marking`
    /// invalidates any in-progress resumable ephemeron/clear cursor.
    pub(crate) weak_dirty: bool,
    /// Set during `Phase::Marking` if any metatable or `__mode` field changed, requiring mode reconciliation.
    pub(crate) weak_modes_dirty: bool,
    /// Interned `"__mode"` string handle for O(1) detection of metatable `__mode` writes.
    mode_name: Option<LocalHandle>,
    /// Interned `"__gc"` string handle for O(1) finalizer lookup during separation.
    gc_name: Option<LocalHandle>,
    /// Interned `""` empty string handle (always rooted by `Vm::names`) for O(1) empty-string interning.
    empty_string: Option<LocalHandle>,
    /// Whether any table in this heap has ever had a non-nil `"__gc"` entry written to it.
    /// Allows GC cycles and `Lua::close` to skip `udata_head` walks completely (zero fuel, zero pointer chasing)
    /// when host/script userdata do not use `__gc` finalizers.
    pub(crate) has_any_gc: bool,
    /// Whether any table's `"__gc"` field or a userdata's metatable was attached during `Phase::Marking`
    /// (requires re-checking `udata_head` if `gc_end_marking` paused past `AtomicStage::Mark`).
    pub(crate) gc_finalizers_dirty: bool,
    /// Head (most recently created) slot index of the intrusive doubly-linked list of live unfinalized userdata.
    pub(crate) udata_head: Option<u32>,
    /// Monotonic userdata creation counter for preserving strict reverse creation order across `Lua::close`.
    udata_seq: u32,
    /// Committed userdata awaiting `__gc` finalization, in deterministic reverse-creation order; always GC-rooted.
    pub(crate) finalizers: FinalizerQueue,
    /// Temporary list staging dead finalizable userdata during `AtomicStage::SeparateFinalizers` before commit.
    pub(crate) staged_finalizers: StagedFinalizers,
    /// Temporary list staging dead weak-table edits during `AtomicStage::ClearWeak` before atomic commit.
    pub(crate) staged_weak_clears: StagedWeakClears,
    /// Waitlist indexing unmarked weak-key entries by key object during `converge_ephemerons`.
    pub(crate) ephemerons: EphemeronWaitlist,
    /// The running call's fuel, which the heap's own work spends too.
    pub(crate) fuel: Fuel,
    /// The object marking is tracing a piece at a time, if any.
    pub(crate) partial: Option<Partial>,
    /// Bytes charged during `Phase::Sweeping` in already-swept arenas or slots that the sweep will not recount.
    pub(crate) swept_delta: usize,
}

/// RAII guard that refunds a transient scratch reservation on drop.
pub(crate) struct TransientGuard<'a> {
    heap: &'a mut Heap,
    bytes: usize,
}

impl Drop for TransientGuard<'_> {
    fn drop(&mut self) {
        self.heap.release_transient(self.bytes);
    }
}

/// What is left to trace of an object marking traces a piece at a time, so that no object, however large, is traced
/// past what the fuel pays for. The order keeps every value found though the script runs between two pieces: a write
/// grays what it writes, and the pieces left only ever hold values the object held when marking reached it.
#[derive(Clone, Debug)]
pub(crate) enum Partial {
    /// A table: its hash entries below `entries`, from the last down (a rebuild only moves an entry down), then its
    /// array values below `array`. The array's length is read when the entries are done, so that a value moved from
    /// an entry into the array (on growing it) while the entries were traced is still found there.
    Table {
        id: LocalHandle,
        entries: usize,
        array: Option<usize>,
        mode: WeakMode,
    },
    /// A suspended coroutine: its stack values below `stack`. A coroutine that runs is traced again when it stops.
    Thread { id: LocalHandle, stack: usize },
    /// A compiled prototype tree: constants from `const_idx`, then child `protos` from `child_idx`, with an
    /// iterative DFS parent stack bounded by `Limits::syntax_depth`.
    Proto {
        proto: Arc<crate::proto::Proto>,
        const_idx: usize,
        child_idx: usize,
        parents: Vec<(Arc<crate::proto::Proto>, usize)>,
    },
}

/// Weak tables registered during `Phase::Marking`, partitioned by their traced [`WeakMode`] in deterministic
/// discovery order. Storage is counted in `Heap::memory` just like [`Gray`], and released before sweeping.
#[derive(Debug, Default)]
pub(crate) struct WeakLists {
    /// Tables traced with `__mode` containing `'k'` only (ephemerons).
    pub(crate) keys: Vec<LocalHandle>,
    /// Tables traced with `__mode` containing `'v'` only.
    pub(crate) values: Vec<LocalHandle>,
    /// Tables traced with `__mode` containing both `'k'` and `'v'`.
    pub(crate) all: Vec<LocalHandle>,
    /// Bytes the vectors grew by that `Heap::count_gray` has not counted yet.
    pub(crate) grown: usize,
}

impl WeakLists {
    fn push_into(vec: &mut Vec<LocalHandle>, grown: &mut usize, id: LocalHandle) {
        if vec.len() == vec.capacity() {
            let before = vec.capacity();
            vec.reserve(1);
            *grown =
                grown.saturating_add((vec.capacity() - before).saturating_mul(LOCAL_HANDLE_BYTES));
        }
        vec.push(id);
    }

    pub(crate) fn push(&mut self, mode: WeakMode, id: LocalHandle) {
        let vec = match mode {
            WeakMode::Keys => &mut self.keys,
            WeakMode::Values => &mut self.values,
            WeakMode::Both => &mut self.all,
            WeakMode::Strong => unreachable!("strong tables are not added to WeakLists"),
        };
        Self::push_into(vec, &mut self.grown, id);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.values.is_empty() && self.all.is_empty()
    }

    pub(crate) fn total_len(&self) -> usize {
        self.keys.len() + self.values.len() + self.all.len()
    }

    pub(crate) fn clear(&mut self) {
        self.keys.clear();
        self.values.clear();
        self.all.clear();
    }

    pub(crate) fn release(&mut self) {
        self.keys = Vec::new();
        self.values = Vec::new();
        self.all = Vec::new();
    }

    pub(crate) fn bytes(&self) -> usize {
        (self.keys.capacity() + self.values.capacity() + self.all.capacity()) * LOCAL_HANDLE_BYTES
    }
}

/// The collector's worklist. Its storage is memory like any other: what it grows by is counted (`Heap::count_gray`)
/// as soon as the operation that grew it is done, and with the rest of the heap at the end of a collection.
#[derive(Debug, Default)]
pub(crate) struct Gray {
    values: Vec<SlotVal>,
    /// The bytes the storage grew by and the heap has not counted yet.
    grown: usize,
}

impl Gray {
    fn make_room(&mut self, more: usize) {
        if self.values.len().saturating_add(more) > self.values.capacity() {
            let before = self.values.capacity();
            self.values.reserve(more);
            self.grown = self
                .grown
                .saturating_add((self.values.capacity() - before).saturating_mul(SLOT_BYTES));
        }
    }

    pub(crate) fn push(&mut self, value: SlotVal) {
        self.make_room(1);
        self.values.push(value);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub(crate) fn last(&self) -> Option<&SlotVal> {
        self.values.last()
    }

    pub(crate) fn pop(&mut self) -> Option<SlotVal> {
        self.values.pop()
    }

    pub(crate) fn clear(&mut self) {
        self.values.clear();
    }

    /// Gives the storage of an empty worklist back.
    pub(crate) fn release(&mut self) {
        debug_assert!(self.values.is_empty(), "only an empty worklist is released");
        self.values = Vec::new();
    }

    /// The counted bytes of the storage.
    pub(crate) fn bytes(&self) -> usize {
        self.values.capacity() * SLOT_BYTES
    }
}

/// Pending userdata awaiting `__gc` finalization, stored in deterministic execution order.
/// Its backing capacity is counted in `Heap::memory` via `Heap::count_gray` and `SweepArena::Threads`.
#[derive(Debug, Default)]
pub(crate) struct FinalizerQueue {
    items: VecDeque<LocalHandle>,
    grown: usize,
}

impl FinalizerQueue {
    pub(crate) fn push_back(&mut self, id: LocalHandle) {
        if self.items.len() == self.items.capacity() {
            let before = self.items.capacity();
            self.items.reserve(1);
            self.grown = self.grown.saturating_add(
                (self.items.capacity() - before).saturating_mul(LOCAL_HANDLE_BYTES),
            );
        }
        self.items.push_back(id);
    }

    pub(crate) fn front(&self) -> Option<&LocalHandle> {
        self.items.front()
    }

    pub(crate) fn pop_front(&mut self) -> Option<LocalHandle> {
        self.items.pop_front()
    }

    pub(crate) fn get(&self, index: usize) -> Option<LocalHandle> {
        self.items.get(index).copied()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    /// Releases the buffer of an empty queue, returning the previously counted bytes.
    pub(crate) fn release_bytes(&mut self) -> usize {
        debug_assert!(
            self.items.is_empty(),
            "only an empty finalizer queue is released"
        );
        debug_assert_eq!(
            self.grown, 0,
            "finalizer growth must be counted before release"
        );
        let released = self.bytes();
        self.items = VecDeque::new();
        released
    }

    pub(crate) fn bytes(&self) -> usize {
        self.items.capacity() * LOCAL_HANDLE_BYTES
    }

    /// Restores strict reverse creation order when `Lua::close` merges already-pending and newly-separated finalizers.
    pub(crate) fn sort_by_reverse_creation(&mut self, userdata: &Arena<Userdata>) {
        self.items.make_contiguous().sort_unstable_by(|&a, &b| {
            userdata
                .get(b)
                .created_seq
                .cmp(&userdata.get(a).created_seq)
        });
    }
}

/// Temporary staging list for dead finalizable userdata collected during `SeparateFinalizers` before atomic commit.
/// Storage is counted in `Heap::memory` and released before sweeping.
#[derive(Debug, Default)]
pub(crate) struct StagedFinalizers {
    items: Vec<LocalHandle>,
    grown: usize,
}

impl StagedFinalizers {
    pub(crate) fn push(&mut self, id: LocalHandle) {
        if self.items.len() == self.items.capacity() {
            let before = self.items.capacity();
            self.items.reserve(1);
            self.grown = self.grown.saturating_add(
                (self.items.capacity() - before).saturating_mul(LOCAL_HANDLE_BYTES),
            );
        }
        self.items.push(id);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    pub(crate) fn clear(&mut self) {
        self.items.clear();
    }

    pub(crate) fn release(&mut self) {
        debug_assert_eq!(
            self.grown, 0,
            "staged finalizer growth must be counted before release"
        );
        self.items = Vec::new();
    }

    pub(crate) fn bytes(&self) -> usize {
        self.items.capacity() * LOCAL_HANDLE_BYTES
    }
}

/// One staged dead weak-table slot edit collected during `AtomicStage::ClearWeak` and applied atomically before sweep.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StagedWeakClear {
    pub(crate) table: LocalHandle,
    pub(crate) index: u32,
    /// Bit 0: `in_entries`, bit 1: `clear_key`.
    pub(crate) flags: u8,
}

const STAGED_WEAK_CLEAR_BYTES: usize = 16;
const _: () = assert!(std::mem::size_of::<StagedWeakClear>() <= STAGED_WEAK_CLEAR_BYTES);

/// Temporary staging list for dead weak-table clears collected during `AtomicStage::ClearWeak` so interrupted
/// weak clearing never exposes a torn snapshot between weak tables.
#[derive(Debug, Default)]
pub(crate) struct StagedWeakClears {
    items: Vec<StagedWeakClear>,
    grown: usize,
}

impl StagedWeakClears {
    pub(crate) fn push(&mut self, clear: StagedWeakClear) {
        if self.items.len() == self.items.capacity() {
            let before = self.items.capacity();
            self.items.reserve(1);
            self.grown = self.grown.saturating_add(
                (self.items.capacity() - before).saturating_mul(STAGED_WEAK_CLEAR_BYTES),
            );
        }
        self.items.push(clear);
    }

    pub(crate) fn clear(&mut self) {
        self.items.clear();
    }

    pub(crate) fn release(&mut self) {
        debug_assert_eq!(
            self.grown, 0,
            "staged weak clear growth must be counted before release"
        );
        self.items = Vec::new();
    }

    pub(crate) fn bytes(&self) -> usize {
        self.items.capacity() * STAGED_WEAK_CLEAR_BYTES
    }
}

const NO_WAIT: u32 = u32::MAX;
const MAX_WAIT_EPOCH: u32 = (1 << 29) - 1;
const WAIT_KEY_MASK: u64 = (1 << 35) - 1;

const WAIT_CHUNK_SHIFT: u32 = 12;
const WAIT_CHUNK_LEN: usize = 1 << WAIT_CHUNK_SHIFT;
const WAIT_CHUNK_MASK: usize = WAIT_CHUNK_LEN - 1;

const WAIT_TAG_TABLE: u8 = 1;
const WAIT_TAG_FUNCTION: u8 = 2;
const WAIT_TAG_USERDATA: u8 = 3;
const WAIT_TAG_THREAD: u8 = 4;
const WAIT_TAG_CELL: u8 = 5;
const WAIT_TAG_STRING: u8 = 6;

#[derive(Clone, Copy, Debug)]
struct WaitBucket {
    /// Low 35 bits: `(tag << 32) | arena_index`; top 29 bits: `epoch` (0 = empty).
    key: u64,
    head: u32,
    tail: u32,
}

impl WaitBucket {
    const EMPTY: Self = Self {
        key: 0,
        head: NO_WAIT,
        tail: NO_WAIT,
    };
}

/// Fixed-step chunked storage for waiting ephemeron value links (9 bytes per node).
///
/// The first chunk grows exponentially up to `WAIT_CHUNK_LEN` so tiny waitlists stay small; subsequent
/// chunks allocate fixed 4096-entry slabs (36 KiB each), preventing large doubling spikes past `Limits::memory`.
#[derive(Debug, Default)]
struct WaitChunk {
    idx: Vec<u32>,
    next: Vec<u32>,
    tag: Vec<u8>,
}

impl WaitChunk {
    fn new(first: bool) -> Self {
        if first {
            Self::default()
        } else {
            Self {
                idx: Vec::with_capacity(WAIT_CHUNK_LEN),
                next: Vec::with_capacity(WAIT_CHUNK_LEN),
                tag: Vec::with_capacity(WAIT_CHUNK_LEN),
            }
        }
    }

    fn push(&mut self, tag: u8, idx: u32, first: bool) {
        if self.idx.len() == self.idx.capacity() {
            let cap = if first {
                (self.idx.capacity().saturating_mul(2)).clamp(16, WAIT_CHUNK_LEN)
            } else {
                WAIT_CHUNK_LEN
            };
            let add = cap.saturating_sub(self.idx.len());
            self.idx.reserve_exact(add);
            self.next.reserve_exact(add);
            self.tag.reserve_exact(add);
        }
        self.idx.push(idx);
        self.next.push(NO_WAIT);
        self.tag.push(tag);
    }

    fn clear(&mut self) {
        self.idx.clear();
        self.next.clear();
        self.tag.clear();
    }

    fn bytes(&self) -> usize {
        self.idx.capacity() * 4 + self.next.capacity() * 4 + self.tag.capacity()
    }
}

#[derive(Debug, Default)]
struct WaitNodes {
    chunks: Vec<WaitChunk>,
    len: usize,
}

impl WaitNodes {
    fn push(&mut self, tag: u8, idx: u32) -> u32 {
        let node_idx = u32::try_from(self.len).expect("waitlist node count fits in u32");
        let chunk_idx = self.len >> WAIT_CHUNK_SHIFT;
        if chunk_idx == self.chunks.len() {
            self.chunks.push(WaitChunk::new(chunk_idx == 0));
        }
        self.chunks[chunk_idx].push(tag, idx, chunk_idx == 0);
        self.len += 1;
        node_idx
    }

    #[inline]
    fn get(&self, node_idx: u32) -> (u8, u32, u32) {
        let chunk = &self.chunks[(node_idx >> WAIT_CHUNK_SHIFT) as usize];
        let slot = (node_idx as usize) & WAIT_CHUNK_MASK;
        (chunk.tag[slot], chunk.idx[slot], chunk.next[slot])
    }

    #[inline]
    fn set_next(&mut self, node_idx: u32, next: u32) {
        let chunk = &mut self.chunks[(node_idx >> WAIT_CHUNK_SHIFT) as usize];
        let slot = (node_idx as usize) & WAIT_CHUNK_MASK;
        chunk.next[slot] = next;
    }

    fn clear(&mut self) {
        for chunk in &mut self.chunks {
            chunk.clear();
        }
        self.len = 0;
    }

    fn release(&mut self) {
        self.chunks = Vec::new();
        self.len = 0;
    }

    fn bytes(&self) -> usize {
        self.chunks.capacity() * WAIT_CHUNK_HEADER_BYTES
            + self.chunks.iter().map(WaitChunk::bytes).sum::<usize>()
    }
}

#[derive(Debug)]
struct WaitRehash {
    target_len: usize,
    fresh: Vec<WaitBucket>,
    old_idx: usize,
    placed: usize,
}

const WAIT_BUCKET_BYTES: usize = 16;
const WAIT_CHUNK_HEADER_BYTES: usize = 72;
const _: () = {
    assert!(std::mem::size_of::<WaitBucket>() <= WAIT_BUCKET_BYTES);
    assert!(std::mem::size_of::<WaitChunk>() <= WAIT_CHUNK_HEADER_BYTES);
};

/// Linear-time ephemeron waitlist indexed by unmarked collectable key object.
///
/// Waiting `(key, value)` entries are registered once during the linear scan of weak-key tables; when `key`
/// transitions `White -> Gray`, its waiting values are spliced onto `ready` in O(1) time so
/// `converge_ephemerons` drains and traces woken values in fuel-bounded slices.
///
/// Rehashes grow with slack (`3 * (waiting_keys + 1)` rounded up to a power of two) so waking and inserting at
/// exact power-of-two counts never triggers repeated rebuilds, and run in prepaid incremental steps.
#[derive(Debug)]
pub(crate) struct EphemeronWaitlist {
    buckets: Vec<WaitBucket>,
    rehash: Option<WaitRehash>,
    nodes: WaitNodes,
    /// Current valid bucket epoch (`1..=MAX_WAIT_EPOCH`). Bumping it clears `buckets` in O(1).
    epoch: u32,
    /// Slots in `buckets` belonging to `self.epoch` (active + woken tombstones).
    occupied: usize,
    /// Distinct keys with active waiting lists (`head != NO_WAIT`).
    waiting_keys: usize,
    ready_head: u32,
    ready_tail: u32,
    counted_bytes: usize,
    pub(crate) grown: usize,
}

impl Default for EphemeronWaitlist {
    fn default() -> Self {
        Self {
            buckets: Vec::new(),
            rehash: None,
            nodes: WaitNodes::default(),
            epoch: 1,
            occupied: 0,
            waiting_keys: 0,
            ready_head: NO_WAIT,
            ready_tail: NO_WAIT,
            counted_bytes: 0,
            grown: 0,
        }
    }
}

impl EphemeronWaitlist {
    #[inline]
    fn raw_key(value: SlotVal) -> Option<u64> {
        let (tag, idx) = match value {
            SlotVal::Table(h) => (u64::from(WAIT_TAG_TABLE), h.index()),
            SlotVal::Function(h) => (u64::from(WAIT_TAG_FUNCTION), h.index()),
            SlotVal::Userdata(h) => (u64::from(WAIT_TAG_USERDATA), h.index()),
            SlotVal::Thread(h) => (u64::from(WAIT_TAG_THREAD), h.index()),
            SlotVal::Cell(h) => (u64::from(WAIT_TAG_CELL), h.index()),
            SlotVal::Nil | SlotVal::Boolean(_) | SlotVal::Number(_) | SlotVal::String(_) => {
                return None;
            }
        };
        Some((tag << 32) | u64::from(idx))
    }

    #[inline]
    fn pack_value(value: SlotVal) -> Option<(u8, u32)> {
        match value {
            SlotVal::Table(h) => Some((WAIT_TAG_TABLE, h.index())),
            SlotVal::Function(h) => Some((WAIT_TAG_FUNCTION, h.index())),
            SlotVal::Userdata(h) => Some((WAIT_TAG_USERDATA, h.index())),
            SlotVal::Thread(h) => Some((WAIT_TAG_THREAD, h.index())),
            SlotVal::Cell(h) => Some((WAIT_TAG_CELL, h.index())),
            SlotVal::String(h) => Some((WAIT_TAG_STRING, h.index())),
            SlotVal::Nil | SlotVal::Boolean(_) | SlotVal::Number(_) => None,
        }
    }

    #[inline]
    fn stamped(&self, raw: u64) -> u64 {
        (u64::from(self.epoch) << 35) | raw
    }

    #[inline]
    fn is_current_epoch(key: u64, epoch: u32) -> bool {
        (key >> 35) as u32 == epoch
    }

    #[inline]
    pub(crate) fn has_waiters(&self) -> bool {
        self.waiting_keys != 0
    }

    #[inline]
    pub(crate) fn has_ready(&self) -> bool {
        self.ready_head != NO_WAIT
    }

    #[inline]
    pub(crate) fn is_rehashing(&self) -> bool {
        self.rehash.is_some()
    }

    #[inline]
    pub(crate) fn needs_rehash(&self) -> bool {
        self.rehash.is_some() || (self.occupied + 1) * 2 > self.buckets.len()
    }

    fn raw_bytes(&self) -> usize {
        let rehash_cap = self.rehash.as_ref().map_or(0, |rh| rh.fresh.capacity());
        self.buckets.capacity().max(rehash_cap) * WAIT_BUCKET_BYTES + self.nodes.bytes()
    }

    fn sync_growth(&mut self) {
        let now = self.raw_bytes();
        if now > self.counted_bytes {
            self.grown = self.grown.saturating_add(now - self.counted_bytes);
            self.counted_bytes = now;
        }
    }

    /// Starts an incremental index rebuild with guaranteed post-rebuild slack (`>= new_len / 6` inserts).
    pub(crate) fn begin_rehash(&mut self) {
        if self.rehash.is_some() {
            return;
        }
        let needed = (self.waiting_keys.saturating_add(1).saturating_mul(3))
            .next_power_of_two()
            .max(16);
        let target_len = needed.max(self.buckets.len());
        self.rehash = Some(WaitRehash {
            target_len,
            fresh: Vec::with_capacity(target_len),
            old_idx: 0,
            placed: 0,
        });
        self.sync_growth();
    }

    /// Remaining prepaid collector work units for the active incremental rehash phase.
    pub(crate) fn rehash_step_remaining(&self) -> usize {
        let Some(rh) = &self.rehash else {
            return 0;
        };
        if rh.fresh.len() < rh.target_len {
            rh.target_len - rh.fresh.len()
        } else {
            self.buckets.len().saturating_sub(rh.old_idx)
        }
    }

    /// Advances the active incremental rehash by up to `budget` prepaid bucket units.
    pub(crate) fn step_rehash(&mut self, budget: usize, hasher: &KeyHasher) {
        let Some(mut rh) = self.rehash.take() else {
            return;
        };
        if rh.fresh.len() < rh.target_len {
            let add = budget.min(rh.target_len - rh.fresh.len());
            rh.fresh.resize(rh.fresh.len() + add, WaitBucket::EMPTY);
            if rh.fresh.len() == rh.target_len && self.buckets.is_empty() {
                self.buckets = rh.fresh;
                self.occupied = 0;
                self.sync_growth();
                return;
            }
            self.rehash = Some(rh);
            return;
        }
        let end = rh.old_idx.saturating_add(budget).min(self.buckets.len());
        let mask = rh.target_len - 1;
        let epoch = self.epoch;
        for slot_ref in &mut self.buckets[rh.old_idx..end] {
            let bucket = *slot_ref;
            if Self::is_current_epoch(bucket.key, epoch) && bucket.head != NO_WAIT {
                slot_ref.head = NO_WAIT;
                slot_ref.tail = NO_WAIT;
                let raw = bucket.key & WAIT_KEY_MASK;
                let mut slot = (hasher.word(9, raw) as usize) & mask;
                while rh.fresh[slot].key != 0 {
                    slot = (slot + 1) & mask;
                }
                rh.fresh[slot] = bucket;
                rh.placed += 1;
            }
        }
        rh.old_idx = end;
        if rh.old_idx >= self.buckets.len() {
            self.buckets = rh.fresh;
            self.occupied = rh.placed;
            debug_assert!(self.occupied >= self.waiting_keys);
            self.sync_growth();
        } else {
            self.rehash = Some(rh);
        }
    }

    pub(crate) fn wait_on(&mut self, key: SlotVal, value: SlotVal, hasher: &KeyHasher) {
        debug_assert!(!self.needs_rehash(), "rehash must complete before wait_on");
        let raw = Self::raw_key(key).expect("ephemeron waitlist keys must be collectable objects");
        let (val_tag, val_idx) =
            Self::pack_value(value).expect("ephemeron waitlist values must be collectable objects");
        let epoch = self.epoch;
        let stamped = self.stamped(raw);
        let mask = self.buckets.len() - 1;
        let mut slot = (hasher.word(9, raw) as usize) & mask;
        loop {
            let bucket = self.buckets[slot];
            if !Self::is_current_epoch(bucket.key, epoch) {
                let node_idx = self.nodes.push(val_tag, val_idx);
                self.sync_growth();
                self.buckets[slot] = WaitBucket {
                    key: stamped,
                    head: node_idx,
                    tail: node_idx,
                };
                self.occupied += 1;
                self.waiting_keys += 1;
                return;
            }
            if bucket.key == stamped {
                if bucket.head == NO_WAIT {
                    let node_idx = self.nodes.push(val_tag, val_idx);
                    self.sync_growth();
                    self.buckets[slot].head = node_idx;
                    self.buckets[slot].tail = node_idx;
                    self.waiting_keys += 1;
                } else {
                    let (tail_tag, tail_idx, _) = self.nodes.get(bucket.tail);
                    if tail_tag == val_tag && tail_idx == val_idx {
                        return;
                    }
                    let node_idx = self.nodes.push(val_tag, val_idx);
                    self.sync_growth();
                    self.nodes.set_next(bucket.tail, node_idx);
                    self.buckets[slot].tail = node_idx;
                }
                return;
            }
            slot = (slot + 1) & mask;
        }
    }

    #[inline]
    fn splice_ready(&mut self, head: u32, tail: u32) {
        if self.ready_tail == NO_WAIT {
            self.ready_head = head;
            self.ready_tail = tail;
        } else {
            self.nodes.set_next(self.ready_tail, head);
            self.ready_tail = tail;
        }
    }

    fn wake_in_buckets(
        buckets: &mut [WaitBucket],
        epoch: u32,
        stamped: u64,
        raw: u64,
        hasher: &KeyHasher,
    ) -> Option<(u32, u32)> {
        if buckets.is_empty() {
            return None;
        }
        let mask = buckets.len() - 1;
        let mut slot = (hasher.word(9, raw) as usize) & mask;
        loop {
            let bucket = &mut buckets[slot];
            if !Self::is_current_epoch(bucket.key, epoch) {
                return None;
            }
            if bucket.key == stamped {
                if bucket.head != NO_WAIT {
                    let head = bucket.head;
                    let tail = bucket.tail;
                    bucket.head = NO_WAIT;
                    bucket.tail = NO_WAIT;
                    return Some((head, tail));
                }
                return None;
            }
            slot = (slot + 1) & mask;
        }
    }

    /// Splices `key`'s waiting list onto the `ready` queue in O(1) time.
    pub(crate) fn wake(&mut self, key: SlotVal, hasher: &KeyHasher) {
        if self.waiting_keys == 0 {
            return;
        }
        let Some(raw) = Self::raw_key(key) else {
            return;
        };
        let epoch = self.epoch;
        let stamped = self.stamped(raw);
        if let Some((head, tail)) =
            Self::wake_in_buckets(&mut self.buckets, epoch, stamped, raw, hasher)
        {
            self.waiting_keys -= 1;
            self.splice_ready(head, tail);
            return;
        }
        if let Some(rh) = &mut self.rehash
            && rh.fresh.len() == rh.target_len
            && let Some((head, tail)) =
                Self::wake_in_buckets(&mut rh.fresh, epoch, stamped, raw, hasher)
        {
            self.waiting_keys -= 1;
            self.splice_ready(head, tail);
        }
    }

    #[inline]
    pub(crate) fn pop_ready(&mut self) -> (u8, u32) {
        let idx = self.ready_head;
        debug_assert_ne!(idx, NO_WAIT, "pop_ready called on empty ready queue");
        let (tag, val_idx, next) = self.nodes.get(idx);
        self.ready_head = next;
        if self.ready_head == NO_WAIT {
            self.ready_tail = NO_WAIT;
        }
        (tag, val_idx)
    }

    /// Rebuilds the waitlist index immediately after a SipHash rekey.
    pub(crate) fn rehash(&mut self, hasher: &KeyHasher) {
        if self.waiting_keys == 0 {
            if self.occupied > 0 {
                self.bump_epoch();
            }
            // Keep any in-progress Phase-1 allocation (`fresh` only holds `EMPTY` buckets so rekeying does
            // not invalidate it, and dropping it would lose progress under repeated rekeys).
            if let Some(rh) = &self.rehash
                && rh.fresh.len() == rh.target_len
            {
                self.rehash = None;
            }
            return;
        }
        // If Phase 1 is still zero-initializing `fresh`, keep it intact and rekey `self.buckets` in place.
        let phase1 = self.rehash.take_if(|rh| rh.fresh.len() < rh.target_len);
        let phase2 = self.rehash.take();
        let target_len = phase2.as_ref().map_or(self.buckets.len(), |rh| {
            rh.target_len.max(self.buckets.len())
        });
        debug_assert!(target_len.is_power_of_two());
        let mut fresh = Vec::with_capacity(target_len);
        fresh.resize(target_len, WaitBucket::EMPTY);
        let old = std::mem::replace(&mut self.buckets, fresh);
        let mask = target_len - 1;
        let epoch = self.epoch;
        let mut placed = 0usize;
        let mut insert_all = |src: Vec<WaitBucket>| {
            for bucket in src {
                if Self::is_current_epoch(bucket.key, epoch) && bucket.head != NO_WAIT {
                    let raw = bucket.key & WAIT_KEY_MASK;
                    let mut slot = (hasher.word(9, raw) as usize) & mask;
                    while self.buckets[slot].key != 0 {
                        slot = (slot + 1) & mask;
                    }
                    self.buckets[slot] = bucket;
                    placed += 1;
                }
            }
        };
        insert_all(old);
        if let Some(rh) = phase2 {
            insert_all(rh.fresh);
        }
        debug_assert_eq!(placed, self.waiting_keys);
        self.occupied = placed;
        self.rehash = phase1;
        self.sync_growth();
    }

    fn bump_epoch(&mut self) {
        self.occupied = 0;
        if self.epoch >= MAX_WAIT_EPOCH {
            self.epoch = 1;
            self.buckets.fill(WaitBucket::EMPTY);
        } else {
            self.epoch += 1;
        }
    }

    pub(crate) fn clear(&mut self) {
        self.rehash = None;
        self.nodes.clear();
        self.ready_head = NO_WAIT;
        self.ready_tail = NO_WAIT;
        self.waiting_keys = 0;
        if self.occupied > 0 {
            self.bump_epoch();
        }
    }

    pub(crate) fn release(&mut self) {
        debug_assert_eq!(
            self.grown, 0,
            "ephemeron waitlist growth must be counted before release"
        );
        self.clear();
        self.buckets = Vec::new();
        self.nodes.release();
        self.epoch = 1;
        self.counted_bytes = 0;
    }

    pub(crate) fn bytes(&self) -> usize {
        self.counted_bytes
    }
}

/// Where the collector is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// No collection runs.
    Idle,
    /// Tracing from the roots: stores into objects gray what they store, and new objects gray what they refer to.
    Marking,
    /// Freeing what the marking did not reach, a few slots at a time.
    Sweeping,
}

/// The counted size of an entry of the string index.
pub(crate) const INTERN_ENTRY: usize = 8;

/// The counted size of a string object beyond its bytes.
pub(crate) const STRING_OVERHEAD: usize = 32;
/// The counted size of a function object.
pub(crate) const FUNCTION_SIZE: usize = 72;
/// The counted size of a cell.
pub(crate) const CELL_SIZE: usize = 24;
/// The counted size of a userdata object (its host data is the host's).
pub(crate) const USERDATA_SIZE: usize = 64;
/// The counted size of a table object beyond its parts.
pub(crate) const TABLE_SIZE: usize = 96;

// An object's counted size covers its arena slot on 64-bit targets, the largest, so an empty slot counts as much as
// the object it held.
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Slot<LuaString>>() <= STRING_OVERHEAD);
    assert!(std::mem::size_of::<Slot<Function>>() <= FUNCTION_SIZE);
    assert!(std::mem::size_of::<Slot<SlotVal>>() <= CELL_SIZE);
    assert!(std::mem::size_of::<Slot<Userdata>>() <= USERDATA_SIZE);
    assert!(std::mem::size_of::<Slot<Table>>() <= TABLE_SIZE);
};

/// Reserves storage in `arena` before building and inserting a value, recording `swept_delta` when sweeping has
/// already passed the slot. `reserve_bytes` is charged upfront (including any side-index growth); `object_bytes` is
/// the slot's own size.
#[allow(clippy::too_many_arguments)]
pub(crate) fn alloc_in_arena<T, const PAGE_SIZE: usize>(
    arena: &mut Arena<T, PAGE_SIZE>,
    memory: &mut usize,
    gc_alloc: &mut usize,
    arena_slack: &mut usize,
    total_memory: usize,
    ceiling: usize,
    fuel: &mut Fuel,
    (phase, swept_delta): (Phase, &mut usize),
    (reserve_bytes, object_bytes, slot_bytes): (usize, usize, usize),
    build: impl FnOnce() -> T,
) -> Result<LocalHandle, LuaError> {
    let had_free = arena.has_free_slot();
    let slack_before = if had_free {
        0
    } else {
        arena.storage_bytes(slot_bytes)
    };
    arena.reserve(
        memory,
        gc_alloc,
        total_memory,
        ceiling,
        reserve_bytes,
        slot_bytes,
        fuel,
    )?;
    let id = arena.insert(build());
    if had_free {
        *arena_slack = arena_slack.saturating_sub(slot_bytes);
    } else {
        *arena_slack = arena_slack
            .saturating_sub(slack_before)
            .saturating_add(arena.storage_bytes(slot_bytes));
    }
    if phase == Phase::Sweeping {
        if arena.is_sweep_done() {
            *swept_delta = swept_delta.saturating_add(reserve_bytes);
        } else if (id.index() as usize) < arena.swept_cursor() {
            *swept_delta = swept_delta.saturating_add(object_bytes);
        }
    }
    Ok(id)
}

/// Moves the string index to `size` entries (a power of two, more than twice the strings), from its own entries.
fn rehash_intern_table(intern: &mut Vec<u64>, interned: usize, size: usize) {
    assert!(size.is_power_of_two(), "the string index is a power of two");
    assert!(
        size > interned * 2,
        "the string index stays at most half full"
    );
    assert!(
        size as u64 <= 1 << 32,
        "the string index is addressed by 32 bits of hash"
    );
    let old = std::mem::replace(intern, vec![0; size]);
    let mask = size - 1;
    for entry in old.into_iter().filter(|&entry| entry != 0) {
        let mut slot = (entry >> 32) as usize & mask;
        while intern[slot] != 0 {
            slot = (slot + 1) & mask;
        }
        intern[slot] = entry;
    }
}

impl Heap {
    pub(crate) fn new(cap: usize, hash_key: [u64; 2], owner: u64) -> Heap {
        Heap {
            strings: Arena::new(owner),
            intern: vec![0; 1024],
            interned: 0,
            tables: Arena::new(owner),
            functions: Arena::new(owner),
            userdata: Arena::new(owner),
            cells: Arena::new(owner),
            threads: Arena::new(owner),
            hasher: KeyHasher::new(hash_key),
            memory: 0,
            arena_slack_bytes: 0,
            gc_alloc: 0,
            swept_freed_slots: 0,
            transient: 0,
            cap,
            ceiling_dirty: false,
            phase: Phase::Idle,
            gray: Gray::default(),
            weak: WeakLists::default(),
            weak_dirty: false,
            weak_modes_dirty: false,
            mode_name: None,
            gc_name: None,
            empty_string: None,
            has_any_gc: false,
            gc_finalizers_dirty: false,
            udata_head: None,
            udata_seq: 0,
            finalizers: FinalizerQueue::default(),
            staged_finalizers: StagedFinalizers::default(),
            staged_weak_clears: StagedWeakClears::default(),
            ephemerons: EphemeronWaitlist::default(),
            fuel: Fuel {
                left: u64::MAX,
                limit: crate::Limit::FuelPerCall,
            },
            partial: None,
            swept_delta: 0,
        }
    }

    /// Allocation-free empty heap used only by a retired placeholder `Vm` during `Vm::with_owned`.
    pub(crate) fn retired_shell() -> Heap {
        Heap {
            strings: Arena::new(0),
            intern: Vec::new(),
            interned: 0,
            tables: Arena::new(0),
            functions: Arena::new(0),
            userdata: Arena::new(0),
            cells: Arena::new(0),
            threads: Arena::new(0),
            hasher: KeyHasher::new([0, 0]),
            memory: 0,
            arena_slack_bytes: 0,
            gc_alloc: 0,
            swept_freed_slots: 0,
            transient: 0,
            cap: 0,
            ceiling_dirty: false,
            phase: Phase::Idle,
            gray: Gray::default(),
            weak: WeakLists::default(),
            weak_dirty: false,
            weak_modes_dirty: false,
            mode_name: None,
            gc_name: None,
            empty_string: None,
            has_any_gc: false,
            gc_finalizers_dirty: false,
            udata_head: None,
            udata_seq: 0,
            finalizers: FinalizerQueue::default(),
            staged_finalizers: StagedFinalizers::default(),
            staged_weak_clears: StagedWeakClears::default(),
            ephemerons: EphemeronWaitlist::default(),
            fuel: Fuel {
                left: 0,
                limit: crate::Limit::FuelPerCall,
            },
            partial: None,
            swept_delta: 0,
        }
    }

    /// Exact sum of empty arena slots and free-list/page-directory storage across all six arenas.
    pub(crate) fn compute_arena_slack(&self) -> usize {
        self.strings.storage_bytes(STRING_OVERHEAD)
            + self.tables.storage_bytes(TABLE_SIZE)
            + self.functions.storage_bytes(FUNCTION_SIZE)
            + self.cells.storage_bytes(CELL_SIZE)
            + self.userdata.storage_bytes(USERDATA_SIZE)
            + self.threads.storage_bytes(crate::vm::THREAD_BYTES)
    }

    /// Recomputes the cached `arena_slack_bytes` after sweep or page reclamation.
    #[inline]
    pub(crate) fn refresh_arena_slack(&mut self) {
        self.arena_slack_bytes = self.compute_arena_slack();
    }

    /// Reusable empty arena slots and free-list storage across all arenas (cached O(1)).
    #[inline(always)]
    pub(crate) fn arena_slack(&self) -> usize {
        debug_assert_eq!(self.arena_slack_bytes, self.compute_arena_slack());
        self.arena_slack_bytes
    }

    /// Exact physical tracked memory (live/unswept objects + intern + aux + stacks + reusable empty arena slots).
    #[inline(always)]
    pub(crate) fn total_memory(&self) -> usize {
        self.memory
            .saturating_add(self.arena_slack().saturating_sub(self.swept_freed_slots))
    }

    /// Remaining physical memory headroom before `ceiling()`.
    #[inline]
    pub(crate) fn room_to_ceiling(&self) -> usize {
        self.ceiling().saturating_sub(self.total_memory())
    }

    /// The hard ceiling: past the cap by a quarter, minus any active transient scratch reservations,
    /// so native scratch and nested allocations share one memory ceiling.
    pub(crate) fn ceiling(&self) -> usize {
        self.cap
            .saturating_add(self.cap / 4)
            .saturating_sub(self.transient)
    }

    /// Reserves `bytes` of transient scratch against the VM memory ceiling before allocation.
    #[inline]
    pub(crate) fn add_transient(&mut self, bytes: usize) -> Result<(), LuaError> {
        let room = self.ceiling().checked_sub(self.total_memory());
        if room.is_none_or(|room| bytes > room) {
            return Err(LuaError::Limit(crate::Limit::Memory));
        }
        self.transient += bytes;
        Ok(())
    }

    /// Releases `bytes` previously reserved with [`Self::add_transient`].
    #[inline]
    pub(crate) fn release_transient(&mut self, bytes: usize) {
        debug_assert!(self.transient >= bytes, "transient reservation underflow");
        self.transient = self.transient.saturating_sub(bytes);
    }

    /// Reserves `bytes` of transient scratch for the lifetime of the returned guard.
    #[inline]
    pub(crate) fn reserve_transient(
        &mut self,
        bytes: usize,
    ) -> Result<TransientGuard<'_>, LuaError> {
        self.add_transient(bytes)?;
        Ok(TransientGuard { heap: self, bytes })
    }

    /// Every value of table `t`'s array part moved up `gap` slots without being written (a prepend that shifts the
    /// array): when `t` is half traced in its array part, its untraced part grows by the same `gap`, so that the
    /// values moved past the cursor are still traced. Any code that shifts an array part this way must call it; no
    /// code does yet (an array part only grows at its end), so only the tests use it.
    #[cfg(test)]
    pub(crate) fn array_shifted(&mut self, t: LocalHandle, gap: usize) {
        if let Some(Partial::Table {
            id,
            array: Some(from),
            ..
        }) = &mut self.partial
        {
            if *id == t {
                *from = from.saturating_add(gap);
            }
        }
    }

    /// Registers the interned `"__mode"` handle once `Names` is initialized.
    pub(crate) fn set_mode_name(&mut self, mode: LocalHandle) {
        self.mode_name = Some(mode);
    }

    /// Registers the interned `"__gc"` handle once `Names` is initialized.
    pub(crate) fn set_gc_name(&mut self, gc: LocalHandle) {
        self.gc_name = Some(gc);
    }

    /// Registers the interned `""` handle once `Names` is initialized.
    pub(crate) fn set_empty_string(&mut self, empty: LocalHandle) {
        self.empty_string = Some(empty);
    }

    /// The current [`WeakMode`] of table `t` from its metatable's `"__mode"` field (O(1) via `Table::meta_mode`).
    #[inline]
    pub(crate) fn weak_mode(&self, t: LocalHandle) -> WeakMode {
        match self.tables.get(t).metatable {
            Some(mt) => self.tables.get(mt).meta_mode,
            None => WeakMode::Strong,
        }
    }

    /// Whether `value` is alive as a weak KEY (`__mode` containing `'k'`) at the end of marking:
    /// primitives and interned strings have value semantics and are never collected; collectable objects are alive
    /// iff marked (`Gray` or `Black`). Finalizable userdata remain alive as weak keys while marked for finalization
    /// so their `__gc` finalizers can inspect weak-keyed side tables.
    #[inline]
    pub(crate) fn is_weak_key_alive(&self, value: SlotVal) -> bool {
        match value {
            SlotVal::Nil | SlotVal::Boolean(_) | SlotVal::Number(_) | SlotVal::String(_) => true,
            SlotVal::Table(t) => self.tables.is_marked(t),
            SlotVal::Function(f) => self.functions.is_marked(f),
            SlotVal::Userdata(u) => self.userdata.is_marked(u),
            SlotVal::Thread(t) => self.threads.is_marked(t),
            SlotVal::Cell(c) => self.cells.is_marked(c),
        }
    }

    /// Whether `value` is alive as a weak VALUE (`__mode` containing `'v'`) at the end of marking:
    /// same as [`is_weak_key_alive`](Self::is_weak_key_alive), except finalized userdata are always cleared from
    /// weak values (matching Lua 5.1 `iscleared` and LuaJIT `gc_mayclear`).
    #[inline]
    pub(crate) fn is_weak_value_alive(&self, value: SlotVal) -> bool {
        match value {
            SlotVal::Userdata(u) => {
                self.userdata.is_marked(u) && !self.userdata.get(u).is_finalized(u.index())
            }
            other => self.is_weak_key_alive(other),
        }
    }

    /// Whether `value` needs no further marking (either a primitive or an already-marked object/string).
    #[inline]
    pub(crate) fn is_value_marked(&self, value: SlotVal) -> bool {
        match value {
            SlotVal::Nil | SlotVal::Boolean(_) | SlotVal::Number(_) => true,
            SlotVal::String(s) => self.strings.is_marked(s),
            SlotVal::Table(t) => self.tables.is_marked(t),
            SlotVal::Function(f) => self.functions.is_marked(f),
            SlotVal::Userdata(u) => self.userdata.is_marked(u),
            SlotVal::Thread(t) => self.threads.is_marked(t),
            SlotVal::Cell(c) => self.cells.is_marked(c),
        }
    }

    /// Marks `value` as reached during `Phase::Marking`: strings transition directly to `Black`
    /// (they have no children); other objects transition `White -> Gray` and are pushed onto `self.gray`
    /// at most once. Returns `true` iff a non-string object was pushed onto `self.gray`.
    /// Callers must follow up with `count_gray()` (or use `barrier`).
    #[inline]
    pub(crate) fn gray_value(&mut self, value: SlotVal) -> bool {
        let marked = match value {
            SlotVal::Nil | SlotVal::Boolean(_) | SlotVal::Number(_) => return false,
            SlotVal::String(s) => {
                self.strings.mark_black(s);
                return false;
            }
            SlotVal::Table(t) => self.tables.mark_gray(t),
            SlotVal::Function(f) => self.functions.mark_gray(f),
            SlotVal::Cell(c) => self.cells.mark_gray(c),
            SlotVal::Userdata(u) => self.userdata.mark_gray(u),
            SlotVal::Thread(t) => self.threads.mark_gray(t),
        };
        if marked {
            self.gray.push(value);
            if self.ephemerons.has_waiters() {
                self.ephemerons.wake(value, &self.hasher);
            }
        }
        marked
    }

    /// Reconstructs a collectable `SlotVal` popped from `Heap::ephemerons` during `Phase::Marking`.
    #[inline]
    pub(crate) fn unpack_wait_value(&self, tag: u8, idx: u32) -> SlotVal {
        match tag {
            WAIT_TAG_TABLE => SlotVal::Table(self.tables.id_at(idx)),
            WAIT_TAG_FUNCTION => SlotVal::Function(self.functions.id_at(idx)),
            WAIT_TAG_USERDATA => SlotVal::Userdata(self.userdata.id_at(idx)),
            WAIT_TAG_THREAD => SlotVal::Thread(self.threads.id_at(idx)),
            WAIT_TAG_CELL => SlotVal::Cell(self.cells.id_at(idx)),
            WAIT_TAG_STRING => SlotVal::String(self.strings.id_at(idx)),
            other => unreachable!("invalid ephemeron waitlist tag {other}"),
        }
    }

    /// Re-grays a coroutine whose stack changed during `Phase::Marking`, pushing it only if not already `Gray`.
    #[inline]
    pub(crate) fn regray_thread(&mut self, id: LocalHandle) {
        if self.threads.force_gray(id) {
            self.gray.push(SlotVal::Thread(id));
            self.weak_dirty = true;
            self.count_gray();
        }
    }

    /// Whether `value` is a primitive or already fully traced (`Black`).
    #[inline]
    pub(crate) fn is_black(&self, value: SlotVal) -> bool {
        match value {
            SlotVal::Nil | SlotVal::Boolean(_) | SlotVal::Number(_) => true,
            SlotVal::String(s) => self.strings.is_black(s),
            SlotVal::Table(t) => self.tables.is_black(t),
            SlotVal::Function(f) => self.functions.is_black(f),
            SlotVal::Cell(c) => self.cells.is_black(c),
            SlotVal::Userdata(u) => self.userdata.is_black(u),
            SlotVal::Thread(t) => self.threads.is_black(t),
        }
    }

    /// The write barrier: while marking, a value stored into an object is grayed (only on `White -> Gray`),
    /// so that the object, if already traced, does not hide it from the collection.
    #[inline(always)]
    pub(crate) fn barrier(&mut self, value: SlotVal) {
        if value.is_gc_object() && self.phase == Phase::Marking {
            if self.gray_value(value) {
                self.weak_dirty = true;
            }
            self.count_gray();
        }
    }

    /// Counts what the collector's worklists (`gray`, `weak`, `finalizers`, `staged_finalizers`) grew by.
    /// They grow with paid work (a store, a trace, separation), so the count may pass the ceiling: the next
    /// check of the cap then collects or refuses.
    #[inline]
    pub(crate) fn count_gray(&mut self) {
        let grown = std::mem::take(&mut self.gray.grown)
            .saturating_add(std::mem::take(&mut self.weak.grown))
            .saturating_add(std::mem::take(&mut self.finalizers.grown))
            .saturating_add(std::mem::take(&mut self.staged_finalizers.grown))
            .saturating_add(std::mem::take(&mut self.staged_weak_clears.grown))
            .saturating_add(std::mem::take(&mut self.ephemerons.grown));
        self.memory = self.memory.saturating_add(grown);
    }

    /// Counts `bytes` more, failing when total physical memory crosses the ceiling.
    #[inline]
    pub(crate) fn charge(&mut self, bytes: usize) -> Result<(), LuaError> {
        let total = self
            .total_memory()
            .checked_add(bytes)
            .ok_or(LuaError::Limit(crate::Limit::Memory))?;
        if total > self.ceiling() {
            return Err(LuaError::Limit(crate::Limit::Memory));
        }
        self.memory = self.memory.saturating_add(bytes);
        self.gc_alloc = self.gc_alloc.saturating_add(bytes);
        Ok(())
    }

    /// Records bytes charged during `Phase::Sweeping` that the sweep has already passed and will not recount.
    #[inline]
    pub(crate) fn record_swept_delta(&mut self, bytes: usize) {
        if self.phase == Phase::Sweeping {
            self.swept_delta = self.swept_delta.saturating_add(bytes);
        }
    }

    /// The interned string with these bytes, made if needed.
    pub(crate) fn intern(&mut self, bytes: &[u8]) -> Result<LocalHandle, LuaError> {
        if bytes.is_empty() {
            if let Some(id) = self.empty_string {
                return Ok(id);
            }
        }
        let hash = self.hasher.bytes(bytes);
        let mask = self.intern.len() - 1;
        let mut slot = home(hash) & mask;
        while self.intern[slot] != 0 {
            let entry = self.intern[slot];
            if entry >> 32 == hash & 0xffff_ffff {
                let id = self.strings.id_at(entry as u32 - 1);
                let s = self.strings.get(id);
                if s.hash == hash && *s.bytes == *bytes {
                    if self.strings.is_condemned_local(id, self.phase) {
                        let slack_before = self.strings.storage_bytes(STRING_OVERHEAD);
                        let evicted = self.strings.evict_condemned(id);
                        self.arena_slack_bytes = self
                            .arena_slack_bytes
                            .saturating_sub(slack_before)
                            .saturating_add(self.strings.storage_bytes(STRING_OVERHEAD));
                        Self::unintern(
                            &mut self.intern,
                            &mut self.interned,
                            id.index(),
                            evicted.hash,
                        );
                        self.memory = self
                            .memory
                            .saturating_sub(STRING_OVERHEAD + evicted.bytes.len());
                        break;
                    }
                    self.strings.keep(id);
                    return Ok(id);
                }
            }
            slot = (slot + 1) & mask;
        }
        let grow = (self.interned + 1) * 2 > self.intern.len();
        let index_growth = if grow {
            // Growth can be the first operation of a call. Fund the rebuild with this call's fuel.
            let slots = self.intern.len();
            let price = slots / 8;
            self.fuel.spend(price as u64).map_err(LuaError::Limit)?;
            crate::work::visit(crate::work::Work::Steps, price);
            slots * INTERN_ENTRY
        } else {
            0
        };
        let object = (STRING_OVERHEAD + index_growth)
            .checked_add(bytes.len())
            .ok_or(LuaError::Limit(crate::Limit::Memory))?;
        let total_memory = self.total_memory();
        let ceiling = self.ceiling();
        let interned = self.interned;
        let id = alloc_in_arena(
            &mut self.strings,
            &mut self.memory,
            &mut self.gc_alloc,
            &mut self.arena_slack_bytes,
            total_memory,
            ceiling,
            &mut self.fuel,
            (self.phase, &mut self.swept_delta),
            (object, STRING_OVERHEAD + bytes.len(), STRING_OVERHEAD),
            || {
                if grow {
                    let next = self.intern.len() * 2;
                    rehash_intern_table(&mut self.intern, interned, next);
                }
                LuaString {
                    bytes: bytes.into(),
                    hash,
                }
            },
        )?;
        let mask = self.intern.len() - 1;
        let mut slot = home(hash) & mask;
        while self.intern[slot] != 0 {
            slot = (slot + 1) & mask;
        }
        self.intern[slot] = ((hash & 0xffff_ffff) << 32) | u64::from(id.index() + 1);
        self.interned += 1;
        Ok(id)
    }

    /// Takes a freed string out of the index, moving later entries of its run back into the gap (so that no lookup
    /// stops early at it).
    fn unintern(intern: &mut [u64], interned: &mut usize, id: u32, hash: u64) {
        let mask = intern.len() - 1;
        let target = ((hash & 0xffff_ffff) << 32) | u64::from(id + 1);
        let mut hole = home(hash) & mask;
        while intern[hole] != target {
            assert_ne!(intern[hole], 0, "a freed string was in the index");
            hole = (hole + 1) & mask;
        }
        let mut next = (hole + 1) & mask;
        while intern[next] != 0 {
            let entry_home = (intern[next] >> 32) as usize & mask;
            // The entry stays when its home lies cyclically in (hole, next]: a lookup from there never passes the hole.
            let stays = if hole < next {
                hole < entry_home && entry_home <= next
            } else {
                hole < entry_home || entry_home <= next
            };
            if !stays {
                intern[hole] = intern[next];
                hole = next;
            }
            next = (next + 1) & mask;
        }
        intern[hole] = 0;
        *interned -= 1;
    }

    /// Sweeps up to `budget` userdata slots, unlinking any freed unfinalized userdata from the intrusive
    /// creation-order list in O(1); as `Arena::sweep`.
    pub(crate) fn sweep_userdata(&mut self, budget: usize) -> (usize, usize, usize) {
        assert_ne!(
            self.userdata.swept,
            usize::MAX,
            "a sweep runs only during a collection"
        );
        let mut cursor = self.userdata.swept;
        let mut walked = 0usize;
        let mut kept = 0usize;
        let mut freed_count = 0usize;
        let free_start = self.userdata.free.len();
        let total_pages = self.userdata.meta.len();
        let shift = Arena::<Userdata>::SHIFT;
        let mask = Arena::<Userdata>::PAGE_MASK;
        while walked < budget {
            let p = cursor >> shift;
            if p >= total_pages {
                break;
            }
            let page_len = self.userdata.page_len(p);
            let o = cursor & mask;
            if o >= page_len {
                cursor = (p + 1) << shift;
                continue;
            }
            let end_o = page_len.min(o.saturating_add(budget - walked));
            for slot_o in o..end_o {
                let idx = (p << shift) | slot_o;
                let freed = {
                    let slot = &mut self.userdata.page_slice_mut(p)[slot_o];
                    debug_assert_ne!(
                        slot.color,
                        Color::Gray,
                        "marking finishes with no gray objects before sweeping"
                    );
                    if std::mem::replace(&mut slot.color, Color::White) != Color::White {
                        kept += slot
                            .object
                            .as_ref()
                            .map_or(0, |ud| USERDATA_SIZE + ud.bytes);
                        None
                    } else if let Some(ud) = slot.object.take() {
                        let gen_val = slot.generation;
                        self.userdata.objects -= 1;
                        self.userdata.meta[p].objects -= 1;
                        freed_count += 1;
                        if gen_val < u32::MAX {
                            self.userdata.free.push(idx as u32);
                        } else {
                            self.userdata.meta[p].retired += 1;
                        }
                        Some(ud)
                    } else {
                        None
                    }
                };
                if let Some(ud) = freed {
                    if !ud.is_finalized(idx as u32) {
                        self.unlink_freed_userdata_links(idx as u32, ud.prev, ud.next);
                    }
                    self.refresh_arena_slack();
                    drop(ud);
                }
            }
            let step = end_o - o;
            walked += step;
            cursor = if end_o == page_len {
                (p + 1) << shift
            } else {
                (p << shift) | end_o
            };
        }
        self.userdata.free[free_start..].reverse();
        self.userdata.swept = cursor;
        self.userdata.unswept_slots = self.userdata.unswept_slots.saturating_sub(walked);
        self.refresh_arena_slack();
        (kept, walked, freed_count)
    }

    /// Patches neighbor links after a freed unfinalized userdata slot `idx` was already removed from `self.userdata`.
    fn unlink_freed_userdata_links(&mut self, idx: u32, prev: u32, next: u32) {
        if prev != NO_LINK {
            self.userdata
                .slot_mut(prev as usize)
                .object
                .as_mut()
                .expect("prev link points to a live userdata")
                .next = next;
        } else {
            debug_assert_eq!(self.udata_head, Some(idx), "head link matches udata_head");
            self.udata_head = (next != NO_LINK).then_some(next);
        }
        if next != NO_LINK {
            self.userdata
                .slot_mut(next as usize)
                .object
                .as_mut()
                .expect("next link points to a live userdata")
                .prev = prev;
        }
    }

    /// Unlinks live unfinalized userdata slot `idx` from the intrusive unfinalized-userdata list in O(1).
    pub(crate) fn unlink_unfinalized_userdata(&mut self, idx: u32) {
        let (prev, next) = {
            let ud = self
                .userdata
                .slot_mut(idx as usize)
                .object
                .as_mut()
                .expect("unlinking a live userdata");
            debug_assert!(
                !ud.is_finalized(idx),
                "only unfinalized userdata live in udata_unfinalized"
            );
            let prev = std::mem::replace(&mut ud.prev, idx);
            let next = std::mem::replace(&mut ud.next, NO_LINK);
            (prev, next)
        };
        self.unlink_freed_userdata_links(idx, prev, next);
    }

    /// The next (older) slot index after `idx` in `udata_unfinalized`, or `None` at the tail.
    #[inline]
    pub(crate) fn userdata_next(&self, idx: u32) -> Option<u32> {
        let next = self
            .userdata
            .slot_ref(idx as usize)
            .object
            .as_ref()
            .expect("udata_unfinalized points to live userdata")
            .next;
        (next != NO_LINK).then_some(next)
    }

    /// Whether the live userdata slot at `idx` has been marked (`Gray` or `Black`).
    #[inline]
    pub(crate) fn userdata_index_is_marked(&self, idx: u32) -> bool {
        self.userdata.slot_ref(idx as usize).color != Color::White
    }

    /// Whether the live userdata at slot `idx` has a metatable with a non-nil `__gc` field.
    #[inline]
    pub(crate) fn has_gc_metamethod(&self, idx: u32) -> bool {
        let Some(gc_name) = self.gc_name else {
            return false;
        };
        let Some(mt) = self
            .userdata
            .slot_ref(idx as usize)
            .object
            .as_ref()
            .and_then(|ud| ud.metatable)
        else {
            return false;
        };
        !self.raw_get(mt, SlotVal::String(gc_name)).is_nil()
    }

    /// Commits `staged_finalizers[start..end]`: for each entry that is still unmarked, unfinalized, and has `__gc`,
    /// unlinks it from `udata_unfinalized`, marks `finalized = true`, and appends it to `finalizers` (preserving
    /// reverse creation order). Graying is deferred until `AtomicStage::RemarkFinalizers` once the entire batch has
    /// committed so interrupted batches never trace newer finalizers before older ones are separated.
    pub(crate) fn commit_staged_finalizers_range(&mut self, start: usize, end: usize) -> bool {
        let mut committed = false;
        for i in start..end {
            let id = self.staged_finalizers.items[i];
            if !self.userdata.is_marked(id)
                && !self.userdata.get(id).is_finalized(id.index())
                && self.has_gc_metamethod(id.index())
            {
                self.unlink_unfinalized_userdata(id.index());
                self.finalizers.push_back(id);
                committed = true;
            }
        }
        self.count_gray();
        committed
    }

    /// Atomically applies all staged dead weak-table clears collected during `AtomicStage::ClearWeak`.
    pub(crate) fn apply_staged_weak_clears(&mut self) {
        let mut last_hash_table: Option<LocalHandle> = None;
        for clear in self.staged_weak_clears.items.drain(..) {
            let idx = clear.index as usize;
            if clear.flags & 1 == 0 {
                self.tables.get_mut(clear.table).clear_array_slot(idx);
            } else {
                if let Some(prev) = last_hash_table
                    && prev != clear.table
                {
                    let freed = self.tables.get_mut(prev).release_scrubbed_hash();
                    self.memory = self.memory.saturating_sub(freed);
                }
                self.tables
                    .get_mut(clear.table)
                    .clear_weak_entry(idx, clear.flags & 2 != 0);
                last_hash_table = Some(clear.table);
            }
        }
        if let Some(prev) = last_hash_table {
            let freed = self.tables.get_mut(prev).release_scrubbed_hash();
            self.memory = self.memory.saturating_sub(freed);
        }
    }

    /// Separates one live unfinalized userdata during `Lua::close` / `lua_close` if it has a non-nil `__gc` field.
    pub(crate) fn separate_one_for_close(&mut self, idx: u32) {
        if self.has_gc_metamethod(idx) {
            let id = self.userdata.id_at(idx);
            self.unlink_unfinalized_userdata(idx);
            self.finalizers.push_back(id);
            self.count_gray();
        }
    }

    /// Sweeps up to `budget` string slots, taking the freed strings out of the index; as `Arena::sweep`.
    pub(crate) fn sweep_strings(&mut self, budget: usize) -> (usize, usize, usize) {
        let Heap {
            strings,
            intern,
            interned,
            ..
        } = self;
        let out = strings.sweep(
            budget,
            |s| STRING_OVERHEAD + s.bytes.len(),
            |id, s| Heap::unintern(intern, interned, id, s.hash),
        );
        self.refresh_arena_slack();
        out
    }

    /// The string index's entries.
    pub(crate) fn intern_size(&self) -> usize {
        self.intern.len()
    }

    /// Shrinks the string index after a sweep left it mostly empty (`shrinkable_intern`).
    pub(crate) fn shrink_intern(&mut self) {
        let size = self.shrunk_intern_size();
        rehash_intern_table(&mut self.intern, self.interned, size);
    }

    /// Shrinks the string index down to the minimum legal power of two (`size > interned * 2`) under cap pressure.
    pub(crate) fn shrink_intern_for_cap(&mut self) {
        let size = self.min_intern_size();
        if size < self.intern.len() {
            rehash_intern_table(&mut self.intern, self.interned, size);
        }
    }

    /// Reclaimable bytes if the string index is shrunk to its minimum legal power of two under cap pressure.
    pub(crate) fn cap_intern_reclaim_bytes(&self) -> usize {
        self.intern
            .len()
            .saturating_sub(self.min_intern_size())
            .saturating_mul(INTERN_ENTRY)
    }

    /// Minimum legal power-of-two size for the string index (at most half full).
    fn min_intern_size(&self) -> usize {
        (self.interned.saturating_mul(2).saturating_add(1))
            .next_power_of_two()
            .max(1024)
    }

    /// Whether the string index is mostly empty enough to shrink.
    pub(crate) fn shrinkable_intern(&self) -> bool {
        self.shrunk_intern_size() * 2 <= self.intern.len()
    }

    /// The size a shrink would give the string index.
    fn shrunk_intern_size(&self) -> usize {
        (self.interned * 4).next_power_of_two().max(1024)
    }

    #[inline(always)]
    pub(crate) fn string(&self, id: LocalHandle) -> &[u8] {
        &self.strings.get(id).bytes
    }

    /// A string's bytes, shared.
    pub(crate) fn string_arc(&self, id: LocalHandle) -> Arc<[u8]> {
        self.strings.get(id).bytes.clone()
    }

    #[inline(always)]
    pub(crate) fn table(&self, id: LocalHandle) -> &Table {
        self.tables.get(id)
    }

    /// Sets a table's metatable (behind the barrier).
    pub(crate) fn set_metatable(&mut self, id: LocalHandle, metatable: Option<LocalHandle>) {
        if let Some(mt) = metatable {
            self.barrier(SlotVal::Table(mt));
        }
        if self.phase == Phase::Marking {
            self.weak_dirty = true;
            self.weak_modes_dirty = true;
        }
        self.tables.get_mut(id).metatable = metatable;
    }

    /// Sets a userdata's metatable (behind the barrier).
    pub(crate) fn set_userdata_metatable(
        &mut self,
        id: LocalHandle,
        metatable: Option<LocalHandle>,
    ) {
        if let Some(mt) = metatable {
            self.barrier(SlotVal::Table(mt));
            if self.phase == Phase::Marking {
                self.gc_finalizers_dirty = true;
            }
        }
        self.userdata.get_mut(id).metatable = metatable;
    }

    /// Sets a userdata's environment table (behind the barrier).
    pub(crate) fn set_userdata_env(&mut self, id: LocalHandle, env: LocalHandle) {
        self.barrier(SlotVal::Table(env));
        self.userdata.get_mut(id).env = Some(env);
    }

    /// Sets a native function's upvalue at `index` (behind the barrier); false if out of bounds or not native.
    pub(crate) fn set_native_upvalue(
        &mut self,
        id: LocalHandle,
        index: usize,
        value: SlotVal,
    ) -> bool {
        self.barrier(value);
        match self.functions.get_mut(id) {
            Function::Native { upvalues, .. } => {
                if let Some(slot) = upvalues.get_mut(index) {
                    *slot = value;
                    true
                } else {
                    false
                }
            }
            Function::Lua { .. } => false,
        }
    }

    /// Replaces the SipHash key and rehashes all live strings and tables in place (zero allocation).
    pub(crate) fn rekey(&mut self, hash_key: [u64; 2]) {
        self.hasher = KeyHasher::new(hash_key);
        let hasher = self.hasher;
        let intern = &mut self.intern;
        intern.fill(0);
        let mask = intern.len() - 1;
        self.strings.for_each_mut(|index, s| {
            let hash = hasher.bytes(&s.bytes);
            s.hash = hash;
            let mut slot = home(hash) & mask;
            while intern[slot] != 0 {
                slot = (slot + 1) & mask;
            }
            intern[slot] = ((hash & 0xffff_ffff) << 32) | u64::from(index + 1);
        });
        let strings = &self.strings;
        self.tables.for_each_mut(|_, table| {
            table.rehash_in_place(|key| match key {
                SlotVal::String(s) => strings
                    .try_slot_ref(s.index() as usize)
                    .filter(|slot| slot.generation == s.generation())
                    .and_then(|slot| slot.object.as_ref())
                    .map_or(0, |st| st.hash),
                SlotVal::Number(n) => hasher.number(n),
                SlotVal::Boolean(b) => hasher.word(2, u64::from(b)),
                SlotVal::Table(t) => hasher.word(3, u64::from(t.index())),
                SlotVal::Function(f) => hasher.word(4, u64::from(f.index())),
                SlotVal::Userdata(u) => hasher.word(5, u64::from(u.index())),
                SlotVal::Thread(t) => hasher.word(6, u64::from(t.index())),
                SlotVal::Nil | SlotVal::Cell(_) => 0,
            });
        });
        self.ephemerons.rehash(&hasher);
        self.count_gray();
    }

    /// Sets a cell's value (behind the barrier).
    #[inline]
    pub(crate) fn set_cell(&mut self, cell: LocalHandle, value: SlotVal) {
        self.barrier(value);
        *self.cells.get_mut(cell) = value;
    }

    /// A new table with room for `array` array items and `hash` other keys, counted before its storage exists.
    #[inline]
    pub(crate) fn new_table(&mut self, array: usize, hash: usize) -> Result<LocalHandle, LuaError> {
        if array == 0
            && hash == 0
            && self.phase == Phase::Idle
            && !self.ceiling_dirty
            && self.transient == 0
            && self.memory <= self.cap
            && self.tables.has_free_slot()
        {
            self.memory = self.memory.saturating_add(TABLE_SIZE);
            self.gc_alloc = self.gc_alloc.saturating_add(TABLE_SIZE);
            self.arena_slack_bytes = self.arena_slack_bytes.saturating_sub(TABLE_SIZE);
            return Ok(self.tables.insert(Table::default()));
        }
        self.new_table_slow(array, hash)
    }

    #[inline(never)]
    fn new_table_slow(&mut self, array: usize, hash: usize) -> Result<LocalHandle, LuaError> {
        let bytes =
            Table::planned_bytes(array, hash).ok_or(LuaError::Limit(crate::Limit::Memory))?;
        let total_memory = self.total_memory();
        let ceiling = self.ceiling();
        alloc_in_arena(
            &mut self.tables,
            &mut self.memory,
            &mut self.gc_alloc,
            &mut self.arena_slack_bytes,
            total_memory,
            ceiling,
            &mut self.fuel,
            (self.phase, &mut self.swept_delta),
            (bytes, bytes, TABLE_SIZE),
            || {
                let table = Table::with_capacity(array, hash);
                debug_assert_eq!(
                    table.bytes(),
                    bytes,
                    "a new table holds the storage planned for it"
                );
                table
            },
        )
    }

    /// Allocates and populates a record table directly from a `TableTemplate` (`Op::DupTable`).
    pub(crate) fn new_record_table(
        &mut self,
        keys: &[LocalHandle],
        values: &[SlotVal],
        index_name: LocalHandle,
    ) -> Result<LocalHandle, LuaError> {
        let bytes =
            Table::planned_bytes(0, keys.len()).ok_or(LuaError::Limit(crate::Limit::Memory))?;
        let total_memory = self.total_memory();
        let ceiling = self.ceiling();
        let strings = &self.strings;
        let id = alloc_in_arena(
            &mut self.tables,
            &mut self.memory,
            &mut self.gc_alloc,
            &mut self.arena_slack_bytes,
            total_memory,
            ceiling,
            &mut self.fuel,
            (self.phase, &mut self.swept_delta),
            (bytes, bytes, TABLE_SIZE),
            || {
                let table = Table::from_record(keys, values, index_name, |ks| strings.get(ks).hash);
                debug_assert_eq!(
                    table.bytes(),
                    bytes,
                    "a new record table holds the storage planned for it"
                );
                table
            },
        )?;
        if self.phase == Phase::Marking {
            for &val in values {
                if !val.is_nil() {
                    self.barrier(val);
                }
            }
            for &ks in keys {
                self.barrier(SlotVal::String(ks));
            }
        }
        Ok(id)
    }

    /// Shallow-clones table `src` into a fresh table with planned clone capacity (`rehash_hash_capacity`) and no
    /// metatable, maintaining GC marking and sweep-delta invariants.
    pub(crate) fn clone_table(
        &mut self,
        src: LocalHandle,
        array_end: usize,
        live_hash: usize,
    ) -> Result<LocalHandle, LuaError> {
        let bytes = Table::planned_clone_bytes(array_end, live_hash)
            .ok_or(LuaError::Limit(crate::Limit::Memory))?;
        let total_memory = self.total_memory();
        let ceiling = self.ceiling();
        let slack_before = self.tables.storage_bytes(TABLE_SIZE);
        self.tables.reserve(
            &mut self.memory,
            &mut self.gc_alloc,
            total_memory,
            ceiling,
            bytes,
            TABLE_SIZE,
            &mut self.fuel,
        )?;
        let cloned = self.tables.get(src).clone_compact(array_end, live_hash);
        debug_assert_eq!(
            cloned.bytes(),
            bytes,
            "a cloned table holds the storage planned for it"
        );
        let id = self.tables.insert(cloned);
        self.arena_slack_bytes = self
            .arena_slack_bytes
            .saturating_sub(slack_before)
            .saturating_add(self.tables.storage_bytes(TABLE_SIZE));
        if self.phase == Phase::Sweeping
            && (self.tables.is_sweep_done() || (id.index() as usize) < self.tables.swept_cursor())
        {
            self.swept_delta = self.swept_delta.saturating_add(bytes);
        }
        if self.phase == Phase::Marking {
            if self.tables.force_gray(id) {
                self.gray.push(SlotVal::Table(id));
                self.weak_dirty = true;
            }
            self.count_gray();
        }
        Ok(id)
    }

    pub(crate) fn new_function(&mut self, function: Function) -> Result<LocalHandle, LuaError> {
        let size = function.bytes();
        self.alloc_function(size, |_| function)
    }

    /// A Lua function of `upvalue_count` upvalues, which `build` makes only once the memory for it is counted and the
    /// arena has room: a refused function allocates nothing.
    #[inline]
    pub(crate) fn new_lua_function(
        &mut self,
        upvalue_count: usize,
        build: impl FnOnce(&Arena<Function>) -> Function,
    ) -> Result<LocalHandle, LuaError> {
        let size = FUNCTION_SIZE + LuaUpvalues::extra_bytes(upvalue_count);
        self.alloc_function(size, |functions| {
            let function = build(functions);
            assert!(
                matches!(&function, Function::Lua { upvalues, .. } if upvalues.len() == upvalue_count),
                "the function built has the upvalues it was reserved for"
            );
            function
        })
    }

    #[inline(always)]
    fn alloc_function(
        &mut self,
        size: usize,
        build: impl FnOnce(&Arena<Function>) -> Function,
    ) -> Result<LocalHandle, LuaError> {
        let fast = size == FUNCTION_SIZE
            && self.phase == Phase::Idle
            && !self.ceiling_dirty
            && self.transient == 0
            && self.memory <= self.cap
            && self.functions.has_free_slot();
        if fast {
            self.memory = self.memory.saturating_add(FUNCTION_SIZE);
            self.gc_alloc = self.gc_alloc.saturating_add(FUNCTION_SIZE);
        } else {
            self.reserve_function_slow(size)?;
        }
        let value = build(&self.functions);
        let id = self.functions.insert(value);
        self.arena_slack_bytes = self.arena_slack_bytes.saturating_sub(FUNCTION_SIZE);
        if !fast {
            self.finish_alloc_function_slow(id, size);
        }
        Ok(id)
    }

    #[cold]
    #[inline(never)]
    fn reserve_function_slow(&mut self, size: usize) -> Result<(), LuaError> {
        let total_memory = self.total_memory();
        let ceiling = self.ceiling();
        let slack_before = self.functions.storage_bytes(FUNCTION_SIZE);
        self.functions.reserve(
            &mut self.memory,
            &mut self.gc_alloc,
            total_memory,
            ceiling,
            size,
            FUNCTION_SIZE,
            &mut self.fuel,
        )?;
        self.arena_slack_bytes = self
            .arena_slack_bytes
            .saturating_sub(slack_before)
            .saturating_add(self.functions.storage_bytes(FUNCTION_SIZE));
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn finish_alloc_function_slow(&mut self, id: LocalHandle, size: usize) {
        if self.phase == Phase::Sweeping
            && (self.functions.is_sweep_done()
                || (id.index() as usize) < self.functions.swept_cursor())
        {
            self.swept_delta = self.swept_delta.saturating_add(size);
        }
        // During marking, queue the new function itself as Gray so `Vm::trace` traces all of its references
        // (upvalues, env, and for Lua closures its `proto` constants/source/nested protos and `gc_protos`).
        if self.phase == Phase::Marking {
            if self.functions.force_gray(id) {
                self.gray.push(SlotVal::Function(id));
                self.weak_dirty = true;
            }
            self.count_gray();
        }
    }

    #[inline(always)]
    pub(crate) fn new_cell(&mut self, value: SlotVal) -> Result<LocalHandle, LuaError> {
        if self.phase == Phase::Idle
            && !self.ceiling_dirty
            && self.transient == 0
            && self.memory <= self.cap
            && self.cells.has_free_slot()
        {
            self.memory = self.memory.saturating_add(CELL_SIZE);
            self.gc_alloc = self.gc_alloc.saturating_add(CELL_SIZE);
            self.arena_slack_bytes = self.arena_slack_bytes.saturating_sub(CELL_SIZE);
            return Ok(self.cells.insert(value));
        }
        self.new_cell_slow(value)
    }

    #[cold]
    #[inline(never)]
    fn new_cell_slow(&mut self, value: SlotVal) -> Result<LocalHandle, LuaError> {
        let total_memory = self.total_memory();
        let ceiling = self.ceiling();
        let id = alloc_in_arena(
            &mut self.cells,
            &mut self.memory,
            &mut self.gc_alloc,
            &mut self.arena_slack_bytes,
            total_memory,
            ceiling,
            &mut self.fuel,
            (self.phase, &mut self.swept_delta),
            (CELL_SIZE, CELL_SIZE, CELL_SIZE),
            || value,
        )?;
        self.barrier(value);
        Ok(id)
    }

    pub(crate) fn new_userdata(
        &mut self,
        data: Box<dyn Any + Send>,
        metatable: Option<LocalHandle>,
    ) -> Result<LocalHandle, LuaError> {
        let bytes = std::mem::size_of_val(data.as_ref());
        self.new_userdata_charged(data, metatable, bytes)
    }

    pub(crate) fn new_userdata_charged(
        &mut self,
        data: Box<dyn Any + Send>,
        metatable: Option<LocalHandle>,
        bytes: usize,
    ) -> Result<LocalHandle, LuaError> {
        let size = bytes
            .checked_add(USERDATA_SIZE)
            .ok_or(LuaError::Limit(crate::Limit::Memory))?;
        if self.udata_seq == u32::MAX {
            self.compact_userdata_ranks()?;
        }
        let total_memory = self.total_memory();
        let ceiling = self.ceiling();
        let seq = self.udata_seq + 1;
        let id = alloc_in_arena(
            &mut self.userdata,
            &mut self.memory,
            &mut self.gc_alloc,
            &mut self.arena_slack_bytes,
            total_memory,
            ceiling,
            &mut self.fuel,
            (self.phase, &mut self.swept_delta),
            (size, size, USERDATA_SIZE),
            || Userdata {
                data,
                metatable,
                env: None,
                bytes,
                prev: NO_LINK,
                next: NO_LINK,
                created_seq: seq,
            },
        )?;
        self.udata_seq = seq;
        // Prepend to the intrusive unfinalized list so walking from `udata_head` visits newest-first (LIFO).
        let idx = id.index();
        let old_head = self.udata_head;
        self.userdata.get_mut(id).next = old_head.unwrap_or(NO_LINK);
        if let Some(old) = old_head {
            self.userdata
                .slot_mut(old as usize)
                .object
                .as_mut()
                .expect("udata_head points to a live userdata")
                .prev = idx;
        }
        self.udata_head = Some(idx);
        if let Some(mt) = metatable {
            self.barrier(SlotVal::Table(mt));
        }
        Ok(id)
    }

    /// After four billion creations, reclaim ranks left by collected userdata. Prepay the scan,
    /// sort and scratch buffer before changing any live rank, so a failed allocation can retry.
    #[cold]
    fn compact_userdata_ranks(&mut self) -> Result<(), LuaError> {
        let live = self.userdata.objects;
        let count = u32::try_from(live)
            .ok()
            .filter(|&n| n < u32::MAX)
            .ok_or(LuaError::Limit(crate::Limit::Memory))?;
        let work = self.userdata.total_slots as u64
            + u64::from(count) * u64::from(1 + u32::BITS - count.leading_zeros());
        self.fuel
            .spend(1 + work / crate::vm::GC_OBJECTS_PER_FUEL as u64)
            .map_err(LuaError::Limit)?;
        let bytes = live
            .checked_mul(std::mem::size_of::<(u32, u32)>())
            .ok_or(LuaError::Limit(crate::Limit::Memory))?;
        let guard = self.reserve_transient(bytes)?;
        let mut order = Vec::with_capacity(live);
        for p in 0..guard.heap.userdata.meta.len() {
            let base = p << Arena::<Userdata>::SHIFT;
            for (o, slot) in guard.heap.userdata.page_slice(p).iter().enumerate() {
                if let Some(ud) = &slot.object {
                    order.push((ud.created_seq, (base | o) as u32));
                }
            }
        }
        order.sort_unstable();
        for (rank, (_, idx)) in order.into_iter().enumerate() {
            guard
                .heap
                .userdata
                .slot_mut(idx as usize)
                .object
                .as_mut()
                .expect("live userdata")
                .created_seq = rank as u32 + 1;
        }
        guard.heap.udata_seq = count;
        Ok(())
    }

    /// The hash of a table key (not nil, not NaN).
    #[inline]
    pub(crate) fn key_hash(&self, key: SlotVal) -> u64 {
        match key {
            SlotVal::String(s) => self.strings.get(s).hash,
            SlotVal::Number(n) => self.hasher.number(n),
            SlotVal::Boolean(b) => self.hasher_word(2, u64::from(b)),
            SlotVal::Table(t) => self.hasher_word(3, u64::from(t.index())),
            SlotVal::Function(f) => self.hasher_word(4, u64::from(f.index())),
            SlotVal::Userdata(u) => self.hasher_word(5, u64::from(u.index())),
            SlotVal::Thread(t) => self.hasher_word(6, u64::from(t.index())),
            SlotVal::Nil | SlotVal::Cell(_) => 0,
        }
    }

    #[inline(always)]
    fn hasher_word(&self, tag: u8, word: u64) -> u64 {
        self.hasher.word(tag, word)
    }

    /// `t[key]` without metamethods.
    #[inline]
    pub(crate) fn raw_get(&self, t: LocalHandle, key: SlotVal) -> SlotVal {
        let table = self.tables.get(t);
        let hash = match key {
            SlotVal::Number(n) => {
                if let Some(idx) = crate::number::to_array_index(n) {
                    if let Some(&value) = table.array().get(idx) {
                        return value;
                    }
                }
                if !table.has_hash() {
                    return SlotVal::Nil;
                }
                self.hasher.number(n)
            }
            SlotVal::String(s) => {
                if !table.has_hash() {
                    return SlotVal::Nil;
                }
                self.strings.get(s).hash
            }
            SlotVal::Nil => return SlotVal::Nil,
            _ => {
                if !table.has_hash() {
                    return SlotVal::Nil;
                }
                self.key_hash(key)
            }
        };
        table.get_string_with_slot(key, hash).0
    }

    /// Clears only an existing entry for failed-operation cleanup, with no allocation or structural changes.
    pub(crate) fn clear_existing(&mut self, table: LocalHandle, key: SlotVal) {
        let hash = self.key_hash(key);
        let cleared_mode = matches!(
            (key, self.mode_name),
            (SlotVal::String(k), Some(mode)) if k == mode
        );
        let mark_weak_dirty = self.phase == Phase::Marking
            && (cleared_mode || self.weak_mode(table) != WeakMode::Strong);
        let tbl = self.tables.get_mut(table);
        tbl.clear_existing(key, hash);
        if cleared_mode {
            tbl.meta_mode = WeakMode::Strong;
            if self.phase == Phase::Marking {
                self.weak_modes_dirty = true;
            }
        }
        if mark_weak_dirty {
            self.weak_dirty = true;
        }
    }

    /// Writes through one budgeted mutation path: all storage is charged before reserving it.
    /// Returns `Some(slot)` when written into `entries[slot]`.
    pub(crate) fn raw_set_budgeted(
        &mut self,
        t: LocalHandle,
        key: SlotVal,
        value: SlotVal,
    ) -> Result<Option<usize>, LuaError> {
        let (updating_mode, updating_gc) = match key {
            SlotVal::String(k) => (
                Some(k) == self.mode_name,
                !value.is_nil() && Some(k) == self.gc_name,
            ),
            _ => (false, false),
        };
        let new_meta_mode = if updating_mode {
            match value {
                SlotVal::String(s) => {
                    let bytes = self.strings.get(s).bytes.as_ref();
                    self.fuel
                        .spend(bytes.len() as u64 / 16)
                        .map_err(LuaError::Limit)?;
                    WeakMode::from_bytes(bytes)
                }
                _ => WeakMode::Strong,
            }
        } else {
            WeakMode::Strong
        };
        let hash = match key {
            SlotVal::Number(number) => WriteHash::Number(number),
            _ => WriteHash::Ready(self.key_hash(key)),
        };
        let hasher = self.hasher;
        let mark_weak_dirty = self.phase == Phase::Marking
            && (updating_mode || self.weak_mode(t) != WeakMode::Strong);
        self.barrier(key);
        self.barrier(value);
        let tables_slack = self.tables.storage_bytes(TABLE_SIZE);
        let cap_ceiling = self.ceiling();
        let swept_freed_slots = self.swept_freed_slots;
        let count_swept =
            self.phase == Phase::Sweeping && (t.index() as usize) < self.tables.swept_cursor();
        let strings = &self.strings;
        let functions = &self.functions;
        let cells = &self.cells;
        let userdata = &self.userdata;
        let threads = &self.threads;
        let memory = &mut self.memory;
        let gc_alloc = &mut self.gc_alloc;
        let swept_delta = &mut self.swept_delta;
        let fuel = &mut self.fuel;
        let mut budget = |work, bytes| {
            fuel.spend(work).map_err(LuaError::Limit)?;
            if bytes > 0 {
                let slack = tables_slack
                    + strings.storage_bytes(STRING_OVERHEAD)
                    + functions.storage_bytes(FUNCTION_SIZE)
                    + cells.storage_bytes(CELL_SIZE)
                    + userdata.storage_bytes(USERDATA_SIZE)
                    + threads.storage_bytes(crate::vm::THREAD_BYTES);
                let ceiling = cap_ceiling.saturating_sub(slack.saturating_sub(swept_freed_slots));
                let total = memory
                    .checked_add(bytes)
                    .ok_or(LuaError::Limit(crate::Limit::Memory))?;
                if total > ceiling {
                    return Err(LuaError::Limit(crate::Limit::Memory));
                }
                *memory = total;
                *gc_alloc = gc_alloc.saturating_add(bytes);
                if count_swept {
                    *swept_delta = swept_delta.saturating_add(bytes);
                }
            }
            Ok(())
        };
        let old_array_len = self.tables.get(t).array().len();
        let slot = self.tables.get_mut(t).set(
            key,
            || match hash {
                WriteHash::Number(number) => hasher.number(number),
                WriteHash::Ready(hash) => hash,
            },
            value,
            &hasher,
            &mut budget,
        )?;
        if self.phase == Phase::Marking {
            let new_array_len = self.tables.get(t).array().len();
            if new_array_len > old_array_len + 1 {
                let mut grayed = false;
                for idx in (old_array_len + 1)..new_array_len {
                    let migrated = self.tables.get(t).array()[idx];
                    if migrated.is_gc_object() && self.gray_value(migrated) {
                        grayed = true;
                    }
                }
                if grayed {
                    self.weak_dirty = true;
                }
                self.count_gray();
            } else if new_array_len == 0 && old_array_len > 0 {
                // Demotion can move untraced array values into the hash part ahead of the mark cursor.
                if let Some(Partial::Table {
                    id,
                    entries,
                    array,
                    mode: WeakMode::Strong | WeakMode::Values,
                }) = &mut self.partial
                {
                    if *id == t {
                        *entries = self.tables.get(t).entry_count();
                        *array = None;
                    }
                }
            }
        }
        if updating_mode {
            self.tables.get_mut(t).meta_mode = new_meta_mode;
            if self.phase == Phase::Marking {
                self.weak_modes_dirty = true;
            }
        }
        if mark_weak_dirty {
            self.weak_dirty = true;
        }
        if updating_gc {
            self.has_any_gc = true;
            if self.phase == Phase::Marking {
                self.gc_finalizers_dirty = true;
            }
        }
        Ok(slot)
    }
}
