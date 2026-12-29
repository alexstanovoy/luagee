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

/// So many bytes are copied for one unit.
pub(super) const BYTES: usize = luagee_core::fuel::BYTES_PER_FUEL;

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
            let left = self.fuel.left() - cost;
            if left < 0 {
                self.fuel.fill(0);
                return Err(self.end(Limit::FuelPerCall));
            }
            self.fuel.fill(left);
        }
        Ok(())
    }

    /// Tries to deduct `trips * per_iter` fuel upfront for a sound counted loop.
    ///
    /// Returns `true` and deducts the total when it fits in `self.fuel.left()`; otherwise leaves `self.fuel`
    /// unchanged and returns `false` so the caller can either fall back to per-iteration metering (when the loop
    /// writes observable state) or exhaust immediately.
    #[inline(always)]
    pub fn try_burn_batch(&mut self, trips: u64, per_iter: u64) -> bool {
        if !FUEL || trips == 0 {
            return true;
        }
        let Some(total) = trips.checked_mul(per_iter) else {
            return false;
        };
        let left = self.fuel.left();
        if left < 0 {
            return false;
        }
        if total <= left as u64 {
            self.fuel.fill(left - total as i64);
            true
        } else {
            false
        }
    }

    /// Exhausts all remaining fuel and returns `FuelPerCall` (used by sound counted-loop batching when a
    /// non-observable loop cannot pay for all trips).
    #[cold]
    #[inline(never)]
    pub fn exhaust_fuel(&mut self) -> super::error::Thrown {
        self.fuel.fill(0);
        self.end(Limit::FuelPerCall)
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

    /// Charges canonical value-copy fuel (`n / 8`) for vararg expansion in generated code.
    #[inline(always)]
    pub fn pay_copy_values(&mut self, n: usize) -> R<()> {
        let cost = luagee_core::fuel::copy_values(n);
        if cost > 0 {
            self.pay(cost)?;
        }
        Ok(())
    }

    /// Charges canonical coroutine value-transfer fuel (`n / 8`) for compiled `coroutine.yield`.
    #[inline(always)]
    pub fn pay_transfer(&mut self, n: usize) -> R<()> {
        let cost = luagee_core::fuel::coroutine_transfer(n);
        if cost > 0 {
            self.pay(cost)?;
        }
        Ok(())
    }

    /// Charges canonical fuel for scanning a string written to a table's `__mode` field (`len / 16`).
    #[inline(always)]
    pub fn pay_weak_mode(&mut self, value: super::Value) -> R<()> {
        if FUEL && value.is_str() {
            let cost = luagee_core::fuel::weak_mode_cost(self.str_len(value));
            if cost > 0 {
                return self.pay(cost);
            }
        }
        Ok(())
    }

    /// Runs `work` against a [`luagee_core::Fuel`] view of this VM's remaining fuel, writing back whatever remains.
    #[inline(always)]
    pub(crate) fn with_core_fuel<T>(&self, work: impl FnOnce(&mut luagee_core::Fuel) -> T) -> T {
        if !FUEL {
            let mut fuel = luagee_core::Fuel {
                left: u64::MAX,
                limit: Limit::FuelPerCall,
            };
            return work(&mut fuel);
        }
        let before = self.fuel.left();
        let mut fuel = luagee_core::Fuel {
            left: if before > 0 { before as u64 } else { 0 },
            limit: Limit::FuelPerCall,
        };
        let out = work(&mut fuel);
        if before >= 0 {
            debug_assert!(fuel.left <= before as u64);
            self.fuel.fill(fuel.left as i64);
        }
        out
    }

    /// Counts what a table's storage changed by (zero fuel under Model A+; growth slack amortizes rehashing).
    #[inline(always)]
    pub(super) fn grown(&mut self, bytes: isize) {
        self.allocated(bytes);
        self.part_with_spare();
        let _ = self.x.spare.take_moved();
    }

    /// Counts bytes just allocated, or given back: they bring the next collection nearer (zero automatic-GC fuel).
    #[inline(always)]
    pub(super) fn allocated(&mut self, bytes: isize) {
        self.debt += bytes;
    }
}
