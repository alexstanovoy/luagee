//! The table library, with LuaJIT's 5.1 extras and its extension modules.

use std::cmp::Ordering;

use luagee_core::fuel;
use luagee_core::table::{
    self as core_table, clamp_new_hint, format_concat_invalid_value, move_key,
    move_needs_overlap_check, plan_move, plan_remove,
};

use super::super::call::{Args, Entry};
use super::super::error::{R, Site, Thrown};
use super::super::num;
use super::super::table::LOOSE;
use super::super::value::{NIL, Value};
use super::super::{CALL, CALL_DEPTH, STACK_LIMIT, UNSET, Vm};

pub const FUNCTIONS: &[(&str, Entry)] = &[
    ("concat", concat),
    ("getn", getn),
    ("insert", insert),
    ("maxn", maxn),
    ("remove", remove),
    ("foreach", foreach),
    ("foreachi", foreachi),
    ("move", move_),
    ("sort", sort),
];

/// What `require "table.new"` and its kin return, and add to `table`.
pub const EXTENSIONS: &[(&str, Entry)] = &[
    ("new", new),
    ("clear", clear),
    ("nkeys", nkeys),
    ("isempty", isempty),
    ("isarray", isarray),
    ("clone", clone),
];

/// An item a sort compares, and which of its places on the stack keeps it: it may leave the table meanwhile.
type Item = (Value, usize);
const LEFT: usize = 0;
const RIGHT: usize = 1;
const PIVOT: usize = 2;

fn new(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let array = clamp_new_hint(vm.check_int(a, 0)?);
    let keys = clamp_new_hint(vm.check_int(a, 1)?);
    vm.pay(fuel::table_new(array, keys))?;
    let t = vm.making(|vm| vm.table_made(array, keys))?;
    vm.ret(a, &[t])
}

fn clear(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let scan = fuel::table_slots_scan(vm.table_slots(t));
    if scan > 0 {
        vm.pay(scan)?;
    }
    vm.clear_all(t)?;
    Ok(0)
}

fn nkeys(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let scan = fuel::table_slots_scan(vm.table_slots(t));
    if scan > 0 {
        vm.pay(scan)?;
    }
    let live = vm.t(t).arr.iter().filter(|v| **v != NIL).count()
        + vm.t(t).entries().iter().filter(|e| e.value != NIL).count()
        + vm.count_slotted(t);
    vm.ret(a, &[Value::int(live as i64)])
}

fn isempty(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let limit = vm.slot_scan_limit();
    let Some((empty, visited)) = vm.table_is_empty(t, limit) else {
        return Err(vm.exhaust_fuel());
    };
    let scan = fuel::table_slots_scan(visited);
    if scan > 0 {
        vm.pay(scan)?;
    }
    vm.ret(a, &[Value::bool(empty)])
}

fn isarray(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let limit = vm.slot_scan_limit();
    let Some((array, visited)) = vm.table_is_array(t, limit) else {
        return Err(vm.exhaust_fuel());
    };
    let scan = fuel::table_slots_scan(visited);
    if scan > 0 {
        vm.pay(scan)?;
    }
    vm.ret(a, &[Value::bool(array)])
}

fn clone(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let (end, keys) = vm.shape(t)?;
    vm.pay(fuel::table_clone(end, keys))?;
    let hash_cap = if keys == 0 {
        0
    } else {
        core_table::rehash_hash_capacity(keys, 0).ok_or_else(|| vm.out_of_memory())?
    };
    let copy = vm.making(|vm| vm.table_made(end, hash_cap))?;
    if let Ok([from, to]) = vm.tables.get_disjoint_mut([t.at(), copy.at()]) {
        to.arr.extend_from_slice(&from.arr[..end]);
    }
    if vm.t(t).has_slots() {
        for (key, value) in vm.ordered_entries(t) {
            if value != NIL {
                if key.is_num() {
                    vm.put_num(copy, key.f(), value)?;
                } else {
                    vm.put_hashed(copy, key, value)?;
                }
            }
        }
    } else {
        for i in 0..vm.t(t).entries().len() {
            let entry = vm.t(t).entries()[i];
            if entry.value != NIL {
                vm.put_hashed(copy, entry.key, entry.value)?;
            }
        }
    }
    vm.ret(a, &[copy])
}

/// LuaJIT's fast path sees a missing first argument as nil.
fn check_table_nil(vm: &mut Vm, a: Args) -> R<Value> {
    if a.n == 0 {
        return Err(vm.arg_error(0, core_table::ERR_TABLE_EXPECTED_NIL));
    }
    vm.check_table(a, 0)
}

fn getn(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = check_table_nil(vm, a)?;
    let n = vm.t(t).border();
    vm.ret(a, &[Value::int(n)])
}

fn maxn(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let (end, _) = vm.shape(t)?;
    let keys = vm.t(t).entries().iter();
    let most = keys
        .filter(|e| e.value != NIL && e.key.is_num())
        .fold(end as f64, |most, e| num::max(most, e.key.f()));
    vm.ret(a, &[Value::num(most)])
}

impl Vm {
    fn slot_scan_limit(&self) -> usize {
        self.with_core_fuel(|f| f.affordable(fuel::VALUES_PER_FUEL))
    }

    /// [`Table::shape`](super::super::Table::shape), charging exact reverse-array + hash slot visits matching
    /// `Table::live_shape` and stopping early when remaining fuel cannot afford the scan.
    pub(super) fn shape(&mut self, t: Value) -> R<(usize, usize)> {
        let limit = self.slot_scan_limit();
        let mut visited = 0usize;
        let mut array_end = 0usize;
        for (i, &value) in self.t(t).arr.iter().enumerate().rev() {
            if visited == limit {
                return Err(self.exhaust_fuel());
            }
            visited += 1;
            if value != NIL {
                array_end = i + 1;
                break;
            }
        }
        let arr_len = self.t(t).arr.len();
        let hash_slots = self.table_slots(t).saturating_sub(arr_len);
        if visited.saturating_add(hash_slots) > limit {
            return Err(self.exhaust_fuel());
        }
        visited += hash_slots;
        let scan = fuel::table_slots_scan(visited);
        if scan > 0 {
            self.pay(scan)?;
        }
        let hash_live = self
            .t(t)
            .entries()
            .iter()
            .filter(|e| e.value != NIL)
            .count();
        Ok((array_end, hash_live + self.count_slotted(t)))
    }

    /// Checks whether `t` is empty, returning `(is_empty, visited_slots)` matching `Table::is_empty_bounded`.
    pub(crate) fn table_is_empty(&self, t: Value, limit: usize) -> Option<(bool, usize)> {
        let mut visited = 0usize;
        for &value in &self.t(t).arr {
            if visited == limit {
                return None;
            }
            visited += 1;
            if value != NIL {
                return Some((false, visited));
            }
        }
        if self.t(t).has_slots() {
            let has_live = self.slotted_has_live_entry(t, &mut visited, limit)?;
            return Some((!has_live, visited));
        }
        for entry in self.t(t).entries() {
            if visited == limit {
                return None;
            }
            visited += 1;
            if entry.value != NIL {
                return Some((false, visited));
            }
        }
        Some((true, visited))
    }

    /// Checks whether `t` contains only contiguous `1..=n` array keys, returning `(is_array, visited_slots)`
    /// matching `Table::is_array_bounded`.
    pub(crate) fn table_is_array(&self, t: Value, limit: usize) -> Option<(bool, usize)> {
        let mut visited = 0usize;
        if self.t(t).has_slots() {
            if self.slotted_has_live_entry(t, &mut visited, limit)? {
                return Some((false, visited));
            }
        } else {
            for entry in self.t(t).entries() {
                if visited == limit {
                    return None;
                }
                visited += 1;
                if entry.value != NIL {
                    return Some((false, visited));
                }
            }
        }
        let mut seen_nil = false;
        for &value in &self.t(t).arr {
            if visited == limit {
                return None;
            }
            visited += 1;
            if value == NIL {
                seen_nil = true;
            } else if seen_nil {
                return Some((false, visited));
            }
        }
        Some((true, visited))
    }

    #[inline(always)]
    pub(super) fn at_int(&self, t: Value, i: i64) -> Value {
        self.t(t).get_int(i, self.seed)
    }

    #[inline(always)]
    pub fn put_int(&mut self, t: Value, i: i64, value: Value) -> R<()> {
        if self.tables[t.at()].set_item(i, value) {
            Ok(())
        } else {
            self.put_int_far(t, i, value)
        }
    }

    #[cold]
    #[inline(never)]
    fn put_int_far(&mut self, t: Value, i: i64, value: Value) -> R<()> {
        let table = &self.tables[t.at()];
        let (at, len) = (num::place(i), table.arr.len());
        if at != len && !table.spans(at, len) {
            return self.put_hashed(t, Value::int(i), value);
        }
        if value == NIL {
            return Ok(());
        }
        self.allow_growth();
        let table = &mut self.tables[t.at()];
        let before = table.storage();
        let spare = &mut self.x.spare;
        let done = table.bridge(at, spare) && table.append(value, self.seed, spare);
        let grown = table.storage() - before;
        let moved_queue = done && len >= 16 && table.arr.is_empty() && table.has_slots();
        self.grown(grown);
        if done {
            if moved_queue && self.is_watching() {
                self.note_array_moved_to_hash(t, Value::int(len as i64 + 1));
            }
            Ok(())
        } else {
            Err(self.out_of_memory())
        }
    }

    /// Notes that neither the length of a table nor the order of its keys shows.
    #[inline(always)]
    pub fn loosen(&mut self, t: Value) {
        self.tables[t.at()].flags |= LOOSE;
    }

    /// `t[n] = value` for a number that is not NaN.
    #[inline(always)]
    pub fn put_num(&mut self, t: Value, n: f64, value: Value) -> R<()> {
        let i = num::int(n);
        if i as f64 == n {
            return self.put_int(t, i, value);
        }
        self.put_hashed(t, Value::num(n), value)
    }

    /// `t[#t + 1] = value`.
    #[inline(always)]
    pub fn append_to(&mut self, t: Value, value: Value) -> R<()> {
        let table = &mut self.tables[t.at()];
        let len = table.arr.len();
        let full = len > 0 && table.arr[len - 1] != NIL || len == 0;
        if full && len < table.arr.capacity() && !table.is_numbered() && value != NIL {
            table.arr.push(value);
            return Ok(());
        }
        let n = table.border();
        self.put_int(t, n + 1, value)
    }

    /// `table.insert(t, position, value)`.
    pub fn insert_at(&mut self, t: Value, position: i64, value: Value) -> R<()> {
        let n = self.t(t).border();
        // From far below the first item there may be more to move than there is time for.
        self.pay(fuel::table_insert_shifts(n, position))?;
        if position < 1 || position > n {
            for i in (position..=n).rev() {
                let moved = self.at_int(t, i);
                self.put_int(t, i + 1, moved)?;
            }
            return self.put_int(t, position, value);
        }
        let last = self.t(t).arr[n as usize - 1];
        self.put_int(t, n + 1, last)?;
        let (from, to) = (position as usize - 1, n as usize);
        match self.tm(t).arr.get_mut(from..to) {
            Some(shifted) => {
                shifted.copy_within(..to - from - 1, 1);
                shifted[0] = value;
            }
            // The array part was a sparse one, moved to the hash part just now.
            None => {
                for i in (position..n).rev() {
                    let moved = self.at_int(t, i);
                    self.put_int(t, i + 1, moved)?;
                }
                self.put_int(t, position, value)?;
            }
        }
        Ok(())
    }

    /// `table.remove(t, position)`, of the last item when it is [`UNSET`]: None when nothing is there to remove.
    #[inline]
    pub fn remove_at(&mut self, t: Value, position: i64) -> R<Option<Value>> {
        let n = self.tables[t.at()].border();
        let position = if position == UNSET { n } else { position };
        let Some(plan) = plan_remove(n, position) else {
            return Ok(None);
        };
        self.pay(plan.fuel)?;
        let table = &mut self.tables[t.at()];
        let items = &mut table.arr[plan.pos_idx..plan.n_idx];
        let removed = items[0];
        items.copy_within(1.., 0);
        items[plan.moves as usize] = NIL;
        Ok(Some(removed))
    }

    /// `table.concat`.
    pub fn table_concat(
        &mut self,
        t: Value,
        separator: &[u8],
        first: i64,
        last: Option<i64>,
    ) -> R<Value> {
        self.built(|vm, out| {
            let last = last.unwrap_or_else(|| vm.t(t).border());
            let mut i = first;
            while i <= last {
                vm.pay(fuel::table_concat_item())?;
                let value = vm.t(t).get_int(i, vm.seed);
                if !vm.add_value(out, value)? {
                    return Err(vm.error(format_concat_invalid_value(value.type_name(), i)));
                }
                if i == last {
                    break;
                }
                vm.add(out, separator)?;
                i += 1;
            }
            Ok(())
        })
    }

    /// `table.sort` by `less`, whose code is `quick`.
    #[inline]
    pub fn sort_by(
        &mut self,
        t: Value,
        less: Value,
        quick: impl Fn(&mut Vm, Value, Value, Value, Value, u32) -> R<Value>,
    ) -> R<()> {
        let (depth, stack_depth) = (self.depth, self.stack_depth);
        let is_lua = self.resolves_to_lua(less);
        let call_depth = if is_lua { depth } else { depth + CALL };
        let call_stack_depth = stack_depth + self.nested_stack_cost(less);
        let sorted = self.sort_with(t, less, |vm, x, y| {
            vm.pay(1_u64)?;
            if depth >= CALL_DEPTH || stack_depth >= STACK_LIMIT {
                return Err(vm.nowhere(Thrown));
            }
            vm.depth = call_depth;
            vm.stack_depth = call_stack_depth;
            let result = quick(vm, less, x, y, NIL, 2);
            result.map(Value::truthy).map_err(|e| vm.nowhere(e))
        });
        self.depth = depth;
        self.stack_depth = stack_depth;
        sorted
    }

    /// Sorts by `less`, which may call `order`: that may collect, and take the items being compared out of the table.
    #[inline(always)]
    pub fn sort_with(
        &mut self,
        t: Value,
        order: Value,
        mut less: impl FnMut(&mut Vm, Value, Value) -> R<bool>,
    ) -> R<()> {
        self.holding(&[NIL, NIL, NIL, t, order], |vm, held| {
            vm.quicksort(t, |vm, (x, x_place), (y, y_place)| {
                (vm.stack[held + x_place], vm.stack[held + y_place]) = (x, y);
                less(vm, x, y)
            })
        })
    }

    /// Lua 5.1's quicksort, step for step: the order of equal elements is part of its result.
    #[inline(never)]
    fn quicksort(
        &mut self,
        t: Value,
        mut less: impl FnMut(&mut Vm, Item, Item) -> R<bool>,
    ) -> R<()> {
        let mut ranges = Vec::new();
        let (mut low, mut high) = (1, self.t(t).border());
        loop {
            while low >= high {
                let Some(range) = ranges.pop() else {
                    return Ok(());
                };
                (low, high) = range;
            }
            let (a, b) = (self.at_int(t, low), self.at_int(t, high));
            if less(self, (b, RIGHT), (a, LEFT))? {
                self.put_int(t, low, b)?;
                self.put_int(t, high, a)?;
            }
            if high - low == 1 {
                low = high;
                continue;
            }
            let middle = i64::midpoint(low, high);
            let (m, l) = (self.at_int(t, middle), self.at_int(t, low));
            if less(self, (m, PIVOT), (l, LEFT))? {
                self.put_int(t, middle, l)?;
                self.put_int(t, low, m)?;
            } else {
                let h = self.at_int(t, high);
                if less(self, (h, RIGHT), (m, PIVOT))? {
                    self.put_int(t, middle, h)?;
                    self.put_int(t, high, m)?;
                }
            }
            if high - low == 2 {
                low = high;
                continue;
            }
            let pivot = self.at_int(t, middle);
            let other = self.at_int(t, high - 1);
            self.put_int(t, middle, other)?;
            self.put_int(t, high - 1, pivot)?;
            let i = self.partition(t, low, high, pivot, &mut less)?;
            if i - low < high - i {
                ranges.push((i + 1, high));
                high = i - 1;
            } else {
                ranges.push((low, i - 1));
                low = i + 1;
            }
        }
    }

    #[inline(always)]
    fn partition(
        &mut self,
        t: Value,
        low: i64,
        high: i64,
        pivot: Value,
        less: &mut impl FnMut(&mut Vm, Item, Item) -> R<bool>,
    ) -> R<i64> {
        let (mut i, mut j) = (low, high - 1);
        loop {
            i += 1;
            let mut left = self.at_int(t, i);
            while less(self, (left, LEFT), (pivot, PIVOT))? {
                if i >= high {
                    return Err(self.error(core_table::ERR_INVALID_ORDER));
                }
                i += 1;
                left = self.at_int(t, i);
            }
            j -= 1;
            let mut right = self.at_int(t, j);
            while less(self, (pivot, PIVOT), (right, RIGHT))? {
                if j <= low {
                    return Err(self.error(core_table::ERR_INVALID_ORDER));
                }
                j -= 1;
                right = self.at_int(t, j);
            }
            if j < i {
                let (last, middle) = (self.at_int(t, high - 1), self.at_int(t, i));
                self.put_int(t, high - 1, middle)?;
                self.put_int(t, i, last)?;
                return Ok(i);
            }
            self.put_int(t, i, right)?;
            self.put_int(t, j, left)?;
        }
    }

    /// `table.sort(t)` by `<`.
    pub fn sort_default(&mut self, t: Value) -> R<()> {
        self.sort_with(t, NIL, |vm, a, b| {
            vm.pay(1_u64)?;
            if a.is_num() && b.is_num() {
                return Ok(a.f() < b.f());
            }
            if a.is_str() && b.is_str() {
                return Ok(vm.cmp_str(a, b)? == Ordering::Less);
            }
            vm.lt(a, b, Site::NONE)
        })
    }
}

fn insert(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    match a.n {
        2 => {
            // All items are one place to the compiler, and no list is so long that the next is none.
            vm.stray(t, Value::int(1), vm.arg(a, 1))?;
            vm.append_to(t, vm.arg(a, 1))?;
        }
        3 => {
            let position = vm.check_int(a, 1)?;
            vm.stray(t, Value::num(position as f64), vm.arg(a, 2))?;
            vm.insert_at(t, position, vm.arg(a, 2))?;
        }
        _ => return Err(vm.error(core_table::ERR_INSERT_ARGC)),
    }
    Ok(0)
}

fn remove(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = check_table_nil(vm, a)?;
    let position = match vm.arg(a, 1) {
        NIL => UNSET,
        _ => vm.check_int(a, 1)?,
    };
    match vm.remove_at(t, position)? {
        Some(removed) => vm.ret(a, &[removed]),
        None => Ok(0),
    }
}

fn concat(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let sep_val = match vm.arg(a, 1) {
        NIL => None,
        _ => Some(vm.check_str(a, 1)?),
    };
    let first = vm.opt_int(a, 2, 1)?;
    let last = match vm.arg(a, 3) {
        NIL => None,
        _ => Some(vm.check_int(a, 3)?),
    };
    let joined = match sep_val {
        None => vm.table_concat(t, b"", first, last)?,
        Some(sep) if sep.is_short() => {
            let (buf, len) = sep.short_bytes();
            vm.table_concat(t, &buf[..len], first, last)?
        }
        Some(sep) => {
            let sep_bytes = vm.strs[sep.at()].bytes().to_vec();
            vm.table_concat(t, &sep_bytes, first, last)?
        }
    };
    vm.ret(a, &[joined])
}

fn sort(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    match vm.arg(a, 1) {
        NIL => vm.sort_default(t)?,
        less if less.is_func() => {
            vm.sort_with(t, less, |vm, x, y| {
                vm.pay(1_u64)?;
                Ok(vm.invoke(less, &[x, y])?.truthy())
            })?;
        }
        _ => return Err(vm.type_error(a, 1, "function")),
    }
    Ok(0)
}

fn foreach(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let f = check_function(vm, a)?;
    let result = vm.holding(&[NIL], |vm, key| {
        loop {
            vm.pay(1_u64)?;
            let Some((k, v)) = vm.next(t, vm.stack[key])? else {
                return Ok(NIL);
            };
            vm.stack[key] = k;
            let result = vm.invoke(f, &[k, v])?;
            if result != NIL {
                return Ok(result);
            }
        }
    })?;
    match result {
        NIL => Ok(0),
        _ => vm.ret(a, &[result]),
    }
}

fn foreachi(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let f = check_function(vm, a)?;
    for i in 1..=vm.t(t).border() {
        vm.pay(1_u64)?;
        let value = vm.at_int(t, i);
        let result = vm.invoke(f, &[Value::int(i), value])?;
        if result != NIL {
            return vm.ret(a, &[result]);
        }
    }
    Ok(0)
}

pub fn check_function(vm: &mut Vm, a: Args) -> R<Value> {
    let f = vm.arg(a, 1);
    if f.is_func() {
        Ok(f)
    } else {
        Err(vm.type_error(a, 1, "function"))
    }
}

/// Validated arguments to `table.move(a1, f, e, t [, a2])`.
pub(super) struct MoveArgs {
    pub(super) source: Value,
    pub(super) first: f64,
    pub(super) last: f64,
    pub(super) to: f64,
    pub(super) target: Value,
}

/// Validates and coerces `table.move` arguments once so async callers never re-charge coercion fuel.
pub(super) fn parse_move(vm: &mut Vm, a: Args) -> R<MoveArgs> {
    let source = check_table_nil(vm, a)?;
    let mut control = |i: usize| match i < a.n {
        true => vm.check_num(a, i),
        false => Err(vm.arg_error(i, core_table::ERR_MOVE_NUM_EXPECTED_NIL)),
    };
    let (first, last, to) = (control(1)?, control(2)?, control(3)?);
    let target = match vm.arg(a, 4) {
        NIL => source,
        _ => vm.check_table(a, 4)?,
    };
    Ok(MoveArgs {
        source,
        first,
        last,
        to,
        target,
    })
}

/// Executes the copy phase of `table.move` after any required overlap `__eq` check has completed.
pub(super) fn finish_move(vm: &mut Vm, a: Args, args: MoveArgs, backward: bool) -> R<usize> {
    if args.last >= args.first {
        let plan = plan_move(args.first, args.last, args.to, backward);
        vm.pay(plan.work)?;
        // Positions may have fractions: they are counted from where the copy starts.
        let mut i = plan.start;
        for _ in 0..plan.work {
            if (plan.backward && i < args.first) || (!plan.backward && i > args.last) {
                break;
            }
            let value = vm.get(args.source, Value::int(move_key(i)));
            vm.put_any(
                args.target,
                Value::int(move_key(num::add(i, plan.difference))),
                value,
            )?;
            let next = num::add(i, plan.step);
            if next == i {
                vm.pay(u64::MAX)?;
            }
            i = next;
        }
    }
    vm.ret(a, &[args.target])
}

fn move_(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let args = parse_move(vm, a)?;
    // Overlapping ranges of one table are copied from the end; the tables are compared as Lua's `==` does.
    let backward = args.last >= args.first
        && move_needs_overlap_check(args.first, args.last, args.to)
        && vm.eq(args.target, args.source, Site::NONE)?;
    finish_move(vm, a, args, backward)
}
