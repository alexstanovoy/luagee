//! The fuel a call has left and which limit ends it.

use crate::Limit;

/// The fuel left and which limit runs out with it.
#[derive(Clone, Copy, Debug)]
pub struct Fuel {
    pub left: u64,
    /// Which limit runs out when `left` does.
    pub limit: Limit,
}

impl Fuel {
    /// Spends `amount`, or spends everything and fails when less is left.
    #[inline]
    pub fn spend(&mut self, amount: u64) -> Result<(), Limit> {
        if self.left < amount {
            return Err(self.exhaust());
        }
        self.left -= amount;
        Ok(())
    }

    /// The units of work, at `per_fuel` units a fuel, that the fuel left pays for, the part of a fuel that a price of
    /// `units / per_fuel` (rounded down) leaves free included.
    #[inline]
    #[must_use]
    pub fn affordable(&self, per_fuel: usize) -> usize {
        usize::try_from(self.left).map_or(usize::MAX, |left| {
            left.saturating_mul(per_fuel).saturating_add(per_fuel - 1)
        })
    }

    /// Ends the call: nothing is left.
    pub fn exhaust(&mut self) -> Limit {
        self.left = 0;
        self.limit
    }
}

#[cfg(test)]
mod tests {
    use super::Fuel;
    use crate::Limit;

    /// The units the fuel left pays for are exactly those whose price, rounded down, the fuel left covers.
    #[test]
    fn affordable_work_is_what_a_rounded_down_price_pays_for() {
        for left in 0..10 {
            for per_fuel in [1, 4, 8, 16] {
                let fuel = Fuel {
                    left,
                    limit: Limit::FuelPerCall,
                };
                let units = fuel.affordable(per_fuel);
                assert!(
                    (units / per_fuel) as u64 <= left,
                    "{left} fuel, {per_fuel} a fuel: {units} units"
                );
                assert!(
                    ((units + 1) / per_fuel) as u64 > left,
                    "{left} fuel, {per_fuel} a fuel: {units} units"
                );
            }
        }
    }
}
