//! Host-held GC roots, addressed by interpreter, slot, and generation.

use crate::heap::Heap;
use crate::value::{LocalHandle, SlotVal};
use crate::{Limit, LuaError};

/// A root allocated by [`Vm::alloc_root`](crate::Vm::alloc_root).
/// Copies refer to the same root until it is freed. A freed ID cannot affect a later root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RootId {
    pub(crate) owner: u64,
    pub(crate) local: LocalHandle,
}

const OCCUPIED: u32 = u32::MAX;
const END_OF_FREE_LIST: u32 = u32::MAX - 1;
const ROOT_SLOT_BYTES: usize = 24;

struct RootSlot {
    value: SlotVal,
    generation: u32,
    next_free: u32,
}

const _: () = assert!(std::mem::size_of::<RootSlot>() <= ROOT_SLOT_BYTES);

#[derive(Default)]
pub(crate) struct RootSlots {
    slots: Vec<RootSlot>,
    free_head: Option<u32>,
    live: usize,
    generation_floor: u32,
    highest_generation: u32,
    issued_slots: u32,
}

impl RootSlots {
    pub(crate) fn alloc(
        &mut self,
        heap: &mut Heap,
        value: SlotVal,
    ) -> Result<LocalHandle, LuaError> {
        let (index, generation) = if let Some(index) = self.free_head {
            let entry = &mut self.slots[index as usize];
            debug_assert!(entry.next_free != OCCUPIED && entry.generation < u32::MAX);
            self.free_head = (entry.next_free != END_OF_FREE_LIST).then_some(entry.next_free);
            entry.generation += 1;
            entry.next_free = OCCUPIED;
            entry.value = value;
            (index, entry.generation)
        } else {
            let index = u32::try_from(self.slots.len())
                .ok()
                .filter(|&index| index < END_OF_FREE_LIST)
                .ok_or(LuaError::Limit(Limit::Memory))?;
            if self.slots.len() == self.slots.capacity() {
                let growth = self.slots.capacity().max(4);
                let bytes = growth
                    .checked_mul(ROOT_SLOT_BYTES)
                    .ok_or(LuaError::Limit(Limit::Memory))?;
                heap.charge(bytes)?;
                self.slots.reserve_exact(growth);
            }
            // Only indexes issued before a slab reset need to exceed past generations.
            let generation = if index < self.issued_slots {
                self.generation_floor + 1
            } else {
                self.issued_slots = index + 1;
                1
            };
            self.slots.push(RootSlot {
                value,
                generation,
                next_free: OCCUPIED,
            });
            (index, generation)
        };
        self.live += 1;
        self.highest_generation = self.highest_generation.max(generation);
        heap.barrier(value);
        Ok(LocalHandle::new(generation, index))
    }

    pub(crate) fn get_mut(&mut self, id: LocalHandle) -> Option<&mut SlotVal> {
        self.entry_mut(id).map(|entry| &mut entry.value)
    }

    fn entry_mut(&mut self, id: LocalHandle) -> Option<&mut RootSlot> {
        self.slots
            .get_mut(id.index() as usize)
            .filter(|entry| entry.next_free == OCCUPIED && entry.generation == id.generation())
    }

    pub(crate) fn free(&mut self, id: LocalHandle) {
        let next = self.free_head.unwrap_or(END_OF_FREE_LIST);
        let Some(entry) = self.entry_mut(id) else {
            return;
        };
        entry.value = SlotVal::Nil;
        if entry.generation == u32::MAX {
            // Keep this slot retired so its old IDs can never be reused.
            entry.next_free = END_OF_FREE_LIST;
        } else {
            entry.next_free = next;
            self.free_head = Some(id.index());
        }
        self.live -= 1;
        if self.live == 0 && self.highest_generation < u32::MAX {
            self.slots.clear();
            self.free_head = None;
            self.generation_floor = self.highest_generation;
        }
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = SlotVal> + '_ {
        self.slots
            .iter()
            .filter(|slot| slot.next_free == OCCUPIED)
            .map(|slot| slot.value)
    }

    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    pub(crate) fn bytes(&self) -> usize {
        self.slots.capacity() * ROOT_SLOT_BYTES
    }

    pub(crate) fn shrink_empty(&mut self) {
        if self.slots.is_empty() {
            self.slots = Vec::new();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retired_slot_does_not_exhaust_the_generation_of_new_slots() {
        let mut heap = Heap::new(1 << 20, [17, 19], 1);
        let mut roots = RootSlots::default();
        let first = roots.alloc(&mut heap, SlotVal::Nil).unwrap();
        roots.slots[0].generation = u32::MAX - 1;
        roots.highest_generation = u32::MAX - 1;
        roots.free(LocalHandle::new(u32::MAX - 1, first.index()));
        roots.shrink_empty();

        let last = roots.alloc(&mut heap, SlotVal::Nil).unwrap();
        assert_eq!(last, LocalHandle::new(u32::MAX, first.index()));
        roots.free(last);
        let fresh = roots.alloc(&mut heap, SlotVal::Nil).unwrap();
        assert_ne!(fresh.index(), last.index());
        roots.free(fresh);
        let recycled = roots.alloc(&mut heap, SlotVal::Nil).unwrap();
        assert_eq!(recycled.index(), fresh.index());
        assert_ne!(recycled, fresh);
        assert!(roots.get_mut(first).is_none());
        assert!(roots.get_mut(last).is_none());
        assert!(roots.get_mut(fresh).is_none());
    }
}
