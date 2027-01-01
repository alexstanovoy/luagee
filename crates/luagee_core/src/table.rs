//! Shared pure `table` library planning, index clamping, bounds checks, and error messages.

use crate::{fuel, number};

/// Maximum array or hash preallocation hint accepted by `table.new(narray, nhash)`.
const NEW_HINT: i64 = 1 << 12;

/// Minimum hash capacity at which rehash growth enforces 25% free-slot headroom.
pub const REHASH_SLACK_MIN_CAP: usize = 64;

/// Whether a list part with `len` places is looked at before it grows: if nothing is at its first place any more and half
/// of it is empty, it is a queue, whose items move to the hash part. `#` and the order of `pairs` tell when that was, so
/// it follows from the length alone, and never from the room that the list's storage has.
#[inline]
#[must_use]
pub const fn may_be_queue(len: usize) -> bool {
    len >= 16 && len.is_power_of_two()
}

/// Minimum power-of-two hash capacity after a rehash that will hold `needed` live entries
/// (the surviving entries plus the pending insert(s)).
///
/// Tables with 64 or more hash slots double whenever more than 3/4 of capacity would be live,
/// leaving at least 25% free slots after every rehash so delete+insert churn at power-of-two
/// occupancy stays amortized O(1).
#[inline]
#[must_use]
pub const fn rehash_hash_capacity(needed: usize, current_cap: usize) -> Option<usize> {
    let Some(min_cap) = needed.checked_next_power_of_two() else {
        return None;
    };
    let mut cap = if min_cap < 4 { 4 } else { min_cap };
    if cap < current_cap {
        cap = current_cap;
    }
    if cap >= REHASH_SLACK_MIN_CAP && needed > cap - cap / 4 {
        cap = match cap.checked_mul(2) {
            Some(doubled) => doubled,
            None => return None,
        };
    }
    Some(cap)
}

pub const ERR_TABLE_EXPECTED_NIL: &str = "table expected, got nil";
pub const ERR_INSERT_ARGC: &str = "wrong number of arguments to 'insert'";
pub const ERR_INVALID_ORDER: &str = "invalid order function for sorting";
pub const ERR_UNPACK_TOO_MANY: &str = "too many results to unpack";
pub const ERR_MOVE_NUM_EXPECTED_NIL: &str = "number expected, got nil";

/// Clamps one `table.new` capacity hint into `0..=NEW_HINT`.
#[inline]
#[must_use]
pub fn clamp_new_hint(n: i64) -> usize {
    n.clamp(0, NEW_HINT) as usize
}

/// Validates and counts the result length of `unpack(t [, i [, j]])`.
#[inline]
pub fn plan_unpack(first: i64, last: i64, max_results: usize) -> Result<usize, &'static str> {
    if first > last {
        return Ok(0);
    }
    let count = (last as i128 - first as i128 + 1) as u128;
    if count >= max_results as u128 {
        return Err(ERR_UNPACK_TOO_MANY);
    }
    Ok(count as usize)
}

/// Precomputed array indices and fuel charge for `table.remove(t [, pos])`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemovePlan {
    pub pos_idx: usize,
    pub n_idx: usize,
    pub moves: u64,
    pub fuel: u64,
}

/// Plans `table.remove(t, position)` over a table with border `len`; returns `None` outside `1..=len`.
#[inline]
#[must_use]
pub const fn plan_remove(len: i64, position: i64) -> Option<RemovePlan> {
    if position < 1 || position > len {
        return None;
    }
    let moves = (len - position) as u64;
    Some(RemovePlan {
        pos_idx: (position - 1) as usize,
        n_idx: len as usize,
        moves,
        fuel: fuel::table_remove_shifts(moves),
    })
}

/// Whether `table.move(a1, first, last, target, a2)` requires comparing `a1 == a2` for overlap.
#[inline]
#[must_use]
pub fn move_needs_overlap_check(first: f64, last: f64, target: f64) -> bool {
    last >= first && target > first && target <= last
}

/// Bounded copy plan for `table.move` once direction (`backward`) is known.
#[derive(Clone, Copy, Debug)]
pub struct MovePlan {
    pub start: f64,
    pub step: f64,
    pub difference: f64,
    pub backward: bool,
    pub work: u64,
}

/// Computes the direction, step, offset, and upfront fuel charge for `table.move`.
#[inline]
#[must_use]
pub fn plan_move(first: f64, last: f64, target: f64, backward: bool) -> MovePlan {
    let step = if backward { -1.0 } else { 1.0 };
    // One extra step covers rounding when a fractional control crosses an integer binade.
    let count = number::add(number::math::floor(number::sub(last, first)), 2.0);
    // A control that cannot advance would loop forever in the reference: exhaust fuel before writing.
    let work = if !count.is_finite()
        || number::add(first, step) == first
        || number::add(last, step) == last
    {
        u64::MAX
    } else {
        count as u64
    };
    MovePlan {
        start: if backward { last } else { first },
        step,
        difference: number::sub(target, first),
        backward,
        work,
    }
}

/// Converts a `table.move` floating-point control value into its LuaJIT 32-bit integer table key.
#[inline(always)]
#[must_use]
pub fn move_key(index: f64) -> i64 {
    i64::from(number::to_int32_indefinite(index))
}

/// Formats `table.concat`'s invalid-element error message.
#[must_use]
pub fn format_concat_invalid_value(type_name: &str, index: i64) -> String {
    format!("invalid value ({type_name}) at index {index} in table for 'concat'")
}

/// The three values a sort holds on to while its comparator runs. The comparator may change the table meanwhile, so
/// an engine keeps them where its collector finds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortSlot {
    Left,
    Right,
    Pivot,
}

/// The table being sorted and the held values, as [`SortMachine`] reaches them.
pub trait SortHost {
    type Value: Copy;
    type Error;

    /// Reads `t[index]`.
    fn get(&mut self, index: i64) -> Self::Value;
    /// Writes `t[a.0] = a.1` and `t[b.0] = b.1` (`pivot` stays rooted if writing may collect).
    fn set_pair(
        &mut self,
        a: (i64, Self::Value),
        b: (i64, Self::Value),
        pivot: Self::Value,
    ) -> Result<(), Self::Error>;
    /// Roots `value` in `slot` when a comparator may collect or suspend.
    fn hold(&mut self, slot: SortSlot, value: Self::Value);
    fn held(&self, slot: SortSlot) -> Self::Value;
    fn invalid_order(&mut self) -> Self::Error;
    /// Saves `[left, right, pivot]` when [`SortMachine::run`] hands off to [`SortMachine::next`].
    #[inline(always)]
    fn save_held(&mut self, left: Self::Value, right: Self::Value, pivot: Self::Value) {
        self.hold(SortSlot::Left, left);
        self.hold(SortSlot::Right, right);
        self.hold(SortSlot::Pivot, pivot);
    }
    /// Accounts for one more pending range before it is pushed.
    #[inline(always)]
    fn reserve(&mut self, _ranges: &mut Vec<(i64, i64)>) -> Result<(), Self::Error> {
        Ok(())
    }
    /// Reads `t[index]` and roots it in `slot`.
    #[inline(always)]
    fn load(&mut self, slot: SortSlot, index: i64) -> Self::Value {
        let value = self.get(index);
        self.hold(slot, value);
        value
    }
}

/// Two values to compare: whether the first goes before the second.
pub type SortPair<H> = (<H as SortHost>::Value, <H as SortHost>::Value);

/// Which comparison the answer passed to [`SortMachine::next`] belongs to.
#[derive(Clone, Copy, Debug)]
enum SortPhase {
    Range,
    LowHigh,
    MiddleLow,
    HighMiddle,
    ScanLeft,
    ScanRight,
}

/// Lua 5.1's quicksort (`auxsort`), suspended at every comparison. Its order of comparisons and of equal elements is
/// observable, so all sorts of both engines run this one.
#[derive(Clone, Debug)]
pub struct SortMachine {
    low: i64,
    high: i64,
    i: i64,
    j: i64,
    pub ranges: Vec<(i64, i64)>,
    phase: SortPhase,
}

#[inline(always)]
fn push_partition(ranges: &mut Vec<(i64, i64)>, low: i64, high: i64, split: i64) -> (i64, i64) {
    if split - low < high - split {
        ranges.push((split + 1, high));
        (low, split - 1)
    } else {
        ranges.push((low, split - 1));
        (split + 1, high)
    }
}

#[inline(always)]
fn place_pivot<H: SortHost>(
    host: &mut H,
    mid: i64,
    high_minus_1: i64,
) -> Result<H::Value, H::Error> {
    let pivot = host.load(SortSlot::Pivot, mid);
    let other = host.get(high_minus_1);
    host.set_pair((mid, other), (high_minus_1, pivot), pivot)?;
    Ok(pivot)
}

#[inline(always)]
fn swap_pair<H: SortHost>(host: &mut H, a: i64, b: i64, pivot: H::Value) -> Result<(), H::Error> {
    let (va, vb) = (host.get(a), host.get(b));
    host.set_pair((a, vb), (b, va), pivot)
}

impl SortMachine {
    #[inline(always)]
    #[must_use]
    pub const fn new(len: i64) -> Self {
        Self {
            low: 1,
            high: len,
            i: 0,
            j: 0,
            ranges: Vec::new(),
            phase: SortPhase::Range,
        }
    }

    /// Goes on with whether the last pair was in order `a < b` (ignored at first), up to the next pair to compare.
    #[inline(always)]
    pub fn next<H: SortHost>(
        &mut self,
        host: &mut H,
        less: bool,
    ) -> Result<Option<SortPair<H>>, H::Error> {
        use SortSlot::{Left, Pivot, Right};
        let middle = self.low + (self.high - self.low) / 2;
        match self.phase {
            SortPhase::Range => return Ok(self.next_range(host)),
            SortPhase::LowHigh => {
                if less {
                    self.store_held(host, (self.low, Right), (self.high, Left))?;
                }
                if self.high - self.low == 1 {
                    self.low = self.high;
                    return Ok(self.next_range(host));
                }
                self.phase = SortPhase::MiddleLow;
                return Ok(Some((host.load(Pivot, middle), host.load(Left, self.low))));
            }
            SortPhase::MiddleLow if less => {
                self.store_held(host, (middle, Left), (self.low, Pivot))?;
            }
            SortPhase::MiddleLow => {
                self.phase = SortPhase::HighMiddle;
                return Ok(Some((host.load(Right, self.high), host.held(Pivot))));
            }
            SortPhase::HighMiddle => {
                if less {
                    self.store_held(host, (middle, Right), (self.high, Pivot))?;
                }
            }
            SortPhase::ScanLeft => {
                if less && self.i >= self.high {
                    return Err(host.invalid_order());
                }
                return Ok(Some(if less {
                    self.scan_left(host)
                } else {
                    self.scan_right(host)
                }));
            }
            SortPhase::ScanRight if less => {
                if self.j <= self.low {
                    return Err(host.invalid_order());
                }
                return Ok(Some(self.scan_right(host)));
            }
            SortPhase::ScanRight if self.j >= self.i => {
                self.store_held(host, (self.i, Right), (self.j, Left))?;
                return Ok(Some(self.scan_left(host)));
            }
            SortPhase::ScanRight => {
                self.split(host)?;
                return Ok(self.next_range(host));
            }
        }
        // The ends and the middle are in order: with no more than those there is nothing to partition.
        if self.high - self.low == 2 {
            self.low = self.high;
            return Ok(self.next_range(host));
        }
        place_pivot(host, middle, self.high - 1)?;
        (self.i, self.j) = (self.low, self.high - 1);
        Ok(Some(self.scan_left(host)))
    }

    /// The same sort with a comparator that answers at once, whose loops stay loops. At the first pair it has no answer
    /// for, returns what it gave instead: [`Self::next`] goes on from there.
    #[inline(always)]
    pub fn run<H: SortHost, S>(
        &mut self,
        host: &mut H,
        mut less: impl FnMut(&mut H, H::Value, H::Value) -> Result<Result<bool, S>, H::Error>,
    ) -> Result<Option<(S, SortPair<H>)>, H::Error> {
        use SortSlot::{Left, Pivot, Right};
        let empty = host.held(Pivot);
        macro_rules! cmp {
            ($phase:ident, $a:expr, $b:expr, $l:expr, $r:expr, $p:expr) => {
                match less(host, $a, $b)? {
                    Ok(answer) => answer,
                    Err(other) => {
                        self.phase = SortPhase::$phase;
                        host.save_held($l, $r, $p);
                        return Ok(Some((other, ($a, $b))));
                    }
                }
            };
        }
        loop {
            while self.low >= self.high {
                let Some(range) = self.ranges.pop() else {
                    return Ok(None);
                };
                (self.low, self.high) = range;
            }
            let (low, high) = (self.low, self.high);
            let (a, b) = (host.load(Left, low), host.load(Right, high));
            if cmp!(LowHigh, b, a, a, b, empty) {
                host.set_pair((low, b), (high, a), empty)?;
            }
            if high - low == 1 {
                self.low = high;
                continue;
            }
            let mid = low + (high - low) / 2;
            let (m, l) = (host.load(Pivot, mid), host.load(Left, low));
            if cmp!(MiddleLow, m, l, l, b, m) {
                host.set_pair((mid, l), (low, m), empty)?;
            } else {
                let h = host.load(Right, high);
                if cmp!(HighMiddle, h, m, l, h, m) {
                    host.set_pair((mid, h), (high, m), empty)?;
                }
            }
            if high - low == 2 {
                self.low = high;
                continue;
            }
            let pivot = place_pivot(host, mid, high - 1)?;
            if let Some(stopped) = self.partition_run(host, low, high, pivot, empty, &mut less)? {
                return Ok(Some(stopped));
            }
        }
    }

    #[inline(always)]
    fn partition_run<H: SortHost, S>(
        &mut self,
        host: &mut H,
        low: i64,
        high: i64,
        pivot: H::Value,
        empty: H::Value,
        less: &mut impl FnMut(&mut H, H::Value, H::Value) -> Result<Result<bool, S>, H::Error>,
    ) -> Result<Option<(S, SortPair<H>)>, H::Error> {
        use SortSlot::{Left, Right};
        let (mut i, mut j) = (low, high - 1);
        macro_rules! scan {
            ($phase:ident, $a:expr, $b:expr, $l:expr, $r:expr) => {
                match less(host, $a, $b)? {
                    Ok(answer) => answer,
                    Err(other) => {
                        (self.i, self.j, self.phase) = (i, j, SortPhase::$phase);
                        host.save_held($l, $r, pivot);
                        return Ok(Some((other, ($a, $b))));
                    }
                }
            };
        }
        loop {
            i += 1;
            let mut left = host.load(Left, i);
            while scan!(ScanLeft, left, pivot, left, empty) {
                if i >= high {
                    return Err(host.invalid_order());
                }
                i += 1;
                left = host.load(Left, i);
            }
            j -= 1;
            let mut right = host.load(Right, j);
            while scan!(ScanRight, pivot, right, left, right) {
                if j <= low {
                    return Err(host.invalid_order());
                }
                j -= 1;
                right = host.load(Right, j);
            }
            if j < i {
                break;
            }
            host.set_pair((i, right), (j, left), pivot)?;
        }
        swap_pair(host, high - 1, i, pivot)?;
        (self.low, self.high) = push_partition(&mut self.ranges, low, high, i);
        Ok(None)
    }

    #[inline(always)]
    fn store_held<H: SortHost>(
        &self,
        host: &mut H,
        a: (i64, SortSlot),
        b: (i64, SortSlot),
    ) -> Result<(), H::Error> {
        host.set_pair(
            (a.0, host.held(a.1)),
            (b.0, host.held(b.1)),
            host.held(SortSlot::Pivot),
        )
    }

    /// Puts the pivot between the halves, goes on with the smaller one and leaves the other for later.
    #[inline(always)]
    fn split<H: SortHost>(&mut self, host: &mut H) -> Result<(), H::Error> {
        swap_pair(host, self.high - 1, self.i, host.held(SortSlot::Pivot))?;
        host.reserve(&mut self.ranges)?;
        (self.low, self.high) = push_partition(&mut self.ranges, self.low, self.high, self.i);
        Ok(())
    }

    #[inline(always)]
    fn next_range<H: SortHost>(&mut self, host: &mut H) -> Option<SortPair<H>> {
        while self.low >= self.high {
            (self.low, self.high) = self.ranges.pop()?;
        }
        self.phase = SortPhase::LowHigh;
        let low = host.load(SortSlot::Left, self.low);
        Some((host.load(SortSlot::Right, self.high), low))
    }

    #[inline(always)]
    fn scan_left<H: SortHost>(&mut self, host: &mut H) -> SortPair<H> {
        self.i += 1;
        self.phase = SortPhase::ScanLeft;
        (
            host.load(SortSlot::Left, self.i),
            host.held(SortSlot::Pivot),
        )
    }

    #[inline(always)]
    fn scan_right<H: SortHost>(&mut self, host: &mut H) -> SortPair<H> {
        self.j -= 1;
        self.phase = SortPhase::ScanRight;
        (
            host.held(SortSlot::Pivot),
            host.load(SortSlot::Right, self.j),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{SortHost, SortMachine, SortSlot, may_be_queue, rehash_hash_capacity};

    struct Slice<'a>(&'a mut [i32], [i32; 3]);

    impl SortHost for Slice<'_> {
        type Value = i32;
        type Error = &'static str;
        fn get(&mut self, index: i64) -> i32 {
            self.0[index as usize - 1]
        }
        fn set_pair(&mut self, a: (i64, i32), b: (i64, i32), _: i32) -> Result<(), &'static str> {
            self.0[a.0 as usize - 1] = a.1;
            self.0[b.0 as usize - 1] = b.1;
            Ok(())
        }
        fn hold(&mut self, slot: SortSlot, value: i32) {
            self.1[slot as usize] = value;
        }
        fn held(&self, slot: SortSlot) -> i32 {
            self.1[slot as usize]
        }
        fn invalid_order(&mut self) -> &'static str {
            super::ERR_INVALID_ORDER
        }
    }

    fn sorted(
        mut items: Vec<i32>,
        less: impl Fn(i32, i32) -> bool,
    ) -> Result<Vec<i32>, &'static str> {
        let mut machine = SortMachine::new(items.len() as i64);
        let mut host = Slice(&mut items, [0; 3]);
        let mut answer = false;
        while let Some((a, b)) = machine.next(&mut host, answer)? {
            answer = less(a, b);
        }
        Ok(items)
    }

    #[test]
    fn a_list_is_looked_at_whenever_its_length_doubled_from_16_on() {
        let looked_at: Vec<usize> = (0..1000).filter(|len| may_be_queue(*len)).collect();
        assert_eq!(looked_at, [16, 32, 64, 128, 256, 512]);
    }

    #[test]
    fn sort_machine_orders_every_length() {
        for len in 0..64 {
            let items: Vec<i32> = (0..len).map(|i| (i * 37 + 13) % 23).collect();
            let mut expected = items.clone();
            expected.sort_unstable();
            assert_eq!(sorted(items, |a, b| a < b), Ok(expected));
        }
    }

    #[test]
    fn sort_run_goes_on_with_next_from_any_comparison() {
        let items: Vec<i32> = (0..31).map(|i| (i * 19 + 7) % 17).collect();
        let expected = sorted(items.clone(), |a, b| a < b);
        for answered in 0..200 {
            let (mut items, mut left) = (items.clone(), answered);
            let mut machine = SortMachine::new(items.len() as i64);
            let mut host = Slice(&mut items, [0; 3]);
            let mut pair = machine
                .run(&mut host, |_, a, b| {
                    left -= 1;
                    Ok(if left < 0 { Err(()) } else { Ok(a < b) })
                })
                .expect("a valid order")
                .map(|((), pair)| pair);
            while let Some((a, b)) = pair {
                pair = machine.next(&mut host, a < b).expect("a valid order");
            }
            assert_eq!(Ok(items), expected, "after {answered} comparisons");
        }
    }

    #[test]
    fn sort_machine_refuses_an_order_that_is_none() {
        assert_eq!(
            sorted(vec![1, 2, 3, 4, 5], |_, _| true),
            Err(super::ERR_INVALID_ORDER)
        );
    }

    #[test]
    fn rehash_hash_capacity_enforces_quarter_slack_from_64_slots() {
        // Below 64 slots, exact power-of-two growth keeps small tables compact.
        assert_eq!(rehash_hash_capacity(1, 0), Some(4));
        assert_eq!(rehash_hash_capacity(4, 0), Some(4));
        assert_eq!(rehash_hash_capacity(5, 4), Some(8));
        assert_eq!(rehash_hash_capacity(32, 32), Some(32));
        assert_eq!(rehash_hash_capacity(33, 32), Some(64));

        // At 64 slots: <= 48 (3/4) stays at 64; 49..=64 doubles to 128.
        assert_eq!(rehash_hash_capacity(48, 64), Some(64));
        assert_eq!(rehash_hash_capacity(49, 64), Some(128));
        assert_eq!(rehash_hash_capacity(63, 64), Some(128));
        assert_eq!(rehash_hash_capacity(64, 64), Some(128));
        assert_eq!(rehash_hash_capacity(65, 64), Some(128));

        // At 128 slots: <= 96 (3/4) stays at 128; 97..=128 doubles to 256.
        assert_eq!(rehash_hash_capacity(96, 128), Some(128));
        assert_eq!(rehash_hash_capacity(97, 128), Some(256));

        // Full 2^k - 1 delete+insert: live = 2^k - 1 -> needed = 2^k doubles to 2^(k+1),
        // then stabilizes at 2^(k+1) on subsequent compactions (50% free!).
        for k in [6u32, 12, 16, 20] {
            let cap = 1usize << k;
            assert_eq!(rehash_hash_capacity(cap, cap), Some(cap * 2));
            assert_eq!(rehash_hash_capacity(cap, cap * 2), Some(cap * 2));
        }

        // Overflow returns None instead of wrapping.
        assert_eq!(rehash_hash_capacity(usize::MAX, 0), None);
        assert_eq!(
            rehash_hash_capacity((usize::MAX >> 1) + 1, 0),
            None,
            "doubling top power of two must overflow cleanly"
        );
    }
}
