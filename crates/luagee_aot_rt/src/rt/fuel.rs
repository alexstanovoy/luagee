//! Fuel, for programs compiled to count it.
//!
//! Generated code pays for its own operations with [`Vm::burn`]. What the runtime does in one go (copies, searches,
//! allocation) is counted here, at about the prices of the interpreter; a collection is paid for by the allocation
//! that made it due. Without the crate's feature `fuel` there is nothing to count with, and none of this is compiled.

#[cfg(feature = "fuel")]
use std::cell::Cell;

use luagee_core::Limit;

use super::Vm;
use super::error::R;

/// Whether this runtime can count fuel. A program compiled to count it does not build with one that cannot.
pub const FUEL: bool = cfg!(feature = "fuel");

/// So many bytes, or values, are copied for one unit.
pub(super) const BYTES: usize = 16;
pub(super) const VALUES: usize = 8;

/// An amount of fuel, as what there is to do is counted: more than pointers can say, where they are small.
pub(crate) trait Units {
    fn units(self) -> u64;
}

impl Units for u64 {
    #[inline(always)]
    fn units(self) -> u64 {
        self
    }
}

impl Units for usize {
    #[inline(always)]
    fn units(self) -> u64 {
        self as u64
    }
}

/// More than any program spends.
pub const ENDLESS: i64 = i64::MAX;

/// What is left to spend. Reading costs as well, so it is a cell.
#[derive(Debug)]
pub struct Tank(#[cfg(feature = "fuel")] Cell<i64>);

impl Tank {
    pub(super) const fn new() -> Tank {
        Tank(
            #[cfg(feature = "fuel")]
            Cell::new(ENDLESS),
        )
    }

    /// What is left: less than nothing once more was spent than there was.
    #[inline(always)]
    pub(crate) fn left(&self) -> i64 {
        #[cfg(feature = "fuel")]
        return self.0.get();
        #[cfg(not(feature = "fuel"))]
        ENDLESS
    }

    #[inline(always)]
    pub(crate) fn fill(&self, _left: i64) {
        #[cfg(feature = "fuel")]
        self.0.set(_left);
    }
}

impl Vm {
    /// Spends fuel; an error once there is none left.
    #[inline(always)]
    pub fn burn(&mut self, cost: i64) -> R<()> {
        if FUEL {
            self.fuel.fill(self.fuel.left() - cost);
            if self.fuel.left() < 0 {
                return Err(self.end(Limit::FuelPerCall));
            }
        }
        Ok(())
    }

    /// Counts work done whether or not there is enough left: if there was not, the next [`Vm::burn`] fails.
    #[inline(always)]
    pub(crate) fn spend(&self, units: impl Units) {
        if FUEL {
            let left = self.fuel.left().saturating_sub_unsigned(units.units());
            // Far from where another subtraction would wrap.
            self.fuel.fill(left.max(i64::MIN / 2));
        }
    }

    /// Pays for work that is not bounded by what is in memory, before it begins.
    #[inline(always)]
    pub(crate) fn pay(&mut self, units: impl Units) -> R<()> {
        self.spend(units);
        self.burn(0)
    }

    /// Makes sure that there is enough for work that counts what it costs itself, but only once it is done.
    #[inline(always)]
    pub(crate) fn afford(&mut self, units: impl Units) -> R<()> {
        let units = units.units();
        if FUEL && self.fuel.left() < i64::try_from(units).unwrap_or(ENDLESS) {
            return self.pay(units);
        }
        Ok(())
    }

    /// Counts what a table's storage changed by, and the entries it moved.
    #[inline(always)]
    pub(super) fn grown(&mut self, bytes: isize) {
        self.allocated(bytes);
        self.part_with_spare();
        if FUEL {
            let moved = self.x.spare.take_moved();
            self.spend(moved);
        }
    }

    /// Counts bytes just allocated, or given back: they bring the next collection nearer, and pay for it.
    #[inline(always)]
    pub(super) fn allocated(&mut self, bytes: isize) {
        self.debt += bytes;
        self.spend(bytes.max(0).unsigned_abs() / BYTES);
    }
}
