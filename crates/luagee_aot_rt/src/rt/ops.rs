//! Lua's operations on values of any type, with their metamethods: what generated code falls back to.

use super::error::{R, Site, Thrown};
use super::num;
use super::table::Entry;
use super::value::{FALSE, NIL, TRUE, Value};
use super::{GLOBALS, MathMode, ObservedMiss, Tm, Vm};
use std::cmp::Ordering;

/// Arithmetic on two operands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
}

impl Op {
    #[inline(always)]
    pub fn apply(self, mode: MathMode, a: f64, b: f64) -> f64 {
        match self {
            Op::Add => num::add(a, b),
            Op::Sub => num::sub(a, b),
            Op::Mul => num::mul(a, b),
            Op::Div => num::div(a, b),
            Op::Mod => num::modulo(a, b),
            Op::Pow => num::by_mode::pow(mode, a, b),
        }
    }

    fn event(self) -> Tm {
        match self {
            Op::Add => Tm::Add,
            Op::Sub => Tm::Sub,
            Op::Mul => Tm::Mul,
            Op::Div => Tm::Div,
            Op::Mod => Tm::Mod,
            Op::Pow => Tm::Pow,
        }
    }
}

/// What an operation comes to: a value, or a metamethod still to be called with its first arguments
/// and an optional `(watched_table_index, observer_generation)` pair for `Tm::Index` misses.
#[derive(Clone, Copy, Debug)]
pub enum Step {
    Value(Value),
    Call(Value, [Value; 3], usize, Tm, (u32, u64)),
}

/// Restores `Vm::finish` state (rooted `__index` key slot, trace site, and pending observed-miss
/// slab entry) on both normal return and Rust panic unwinding.
struct FinishScope<'a> {
    vm: &'a mut Vm,
    prev_top: usize,
    prev_here: Option<Site>,
    miss: Option<ObservedMiss>,
}

impl Drop for FinishScope<'_> {
    fn drop(&mut self) {
        if let Some(prev_here) = self.prev_here.take() {
            self.vm.unhandle(prev_here);
        }
        if let Some(miss) = self.miss.take() {
            self.vm.drop_observed_miss(miss);
        }
        self.vm.top = self.prev_top;
    }
}

/// How deep a chain of `__index` or `__newindex` tables may go.
pub(super) const CHAIN: usize = 100;

impl Vm {
    // --- tables ---------------------------------------------------------------------------------------------

    /// The slot a layout gives a key.
    #[inline]
    pub(super) fn slot_of(&self, layout: u32, key: Value) -> Option<usize> {
        self.x.program.layouts[layout as usize]
            .iter()
            .position(|k| *k == key)
    }

    /// `rawget`.
    #[inline]
    pub fn get(&self, t: Value, key: Value) -> Value {
        if key.is_num() {
            return self.tables[t.at()].get_num(key.f(), self.seed);
        }
        self.get_entry(t, key).0
    }

    /// `rawget` with a key that is no number: the value, and its place among the hash entries if it is there.
    #[inline]
    pub fn get_entry(&self, t: Value, key: Value) -> (Value, usize) {
        let table = &self.tables[t.at()];
        if table.has_slots()
            && let Some(slot) = self.slot_of(table.layout, key)
        {
            let value = match t {
                GLOBALS => self.s[self.x.program.first_global + slot],
                _ => table.slot(slot),
            };
            return (value, usize::MAX);
        }
        table.entry_of(key, self.seed)
    }

    /// `t[key] = value`, if the key is still at a place [`Vm::get_entry`] found it at.
    #[inline(always)]
    pub fn put_at(&mut self, t: Value, key: Value, place: usize, value: Value) -> bool {
        if key == Tm::Mode.name() {
            return false;
        }
        let watching = self.is_watching();
        let table = &mut self.tables[t.at()];
        let track_revive = watching && table.has_slots() && value != NIL;
        let there = |entry: &&mut Entry| {
            entry.key == key && key != NIL && !(track_revive && entry.value == NIL)
        };
        let entry = table.hash.get_mut(place).filter(there);
        let found = entry.is_some();
        if let Some(entry) = entry {
            entry.value = value;
            table.absent.set(0);
        }
        found
    }

    /// Writes a field of a key that is neither nil nor NaN, without metamethods. Only a table that needs more memory than
    /// there may be refuses it.
    #[inline]
    pub fn put(&mut self, t: Value, key: Value, value: Value) -> R<()> {
        if key.is_num() {
            return self.put_num(t, key.f(), value);
        }
        self.put_far(t, key, value)
    }

    /// Writes a hash entry for a canonical key that is neither nil nor NaN.
    #[inline(always)]
    pub(super) fn put_hashed(&mut self, t: Value, key: Value, value: Value) -> R<()> {
        let hash = self.seed.hash(key);
        if self.is_watching() && self.tables[t.at()].has_slots() {
            if self.tables[t.at()].update_live_or_nil(key, value, hash) {
                return Ok(());
            }
            return self.put_hashed_slotted(t, key, value, hash);
        }
        if self.tables[t.at()].insert(key, value, hash) {
            Ok(())
        } else {
            self.put_in_new_room(t, key, value)
        }
    }

    #[cold]
    #[inline(never)]
    fn put_hashed_slotted(&mut self, t: Value, key: Value, value: Value, hash: u32) -> R<()> {
        if !self.tables[t.at()].insert(key, value, hash) {
            self.put_in_new_room(t, key, value)?;
        }
        self.note_hash_key(t, key);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn put_in_new_room(&mut self, t: Value, key: Value, value: Value) -> R<()> {
        self.allow_growth();
        let table = &mut self.tables[t.at()];
        let before = table.storage();
        if !table.rehash(0, self.seed, &mut self.x.spare) {
            return Err(self.out_of_memory());
        }
        table.push_entry(key, value, self.seed.hash(key));
        let grown = table.storage() - before;
        self.grown(grown);
        Ok(())
    }

    #[inline(never)]
    fn put_far(&mut self, t: Value, key: Value, value: Value) -> R<()> {
        if key == Tm::Mode.name() {
            self.pay_weak_mode(value)?;
        }
        let table = self.t(t);
        if table.has_slots()
            && let Some(slot) = self.slot_of(table.layout, key)
        {
            // It may be a metatable, the globals too.
            self.tm(t).absent.set(0);
            if t == GLOBALS {
                let g = self.x.program.first_global + slot;
                if self.is_watching() {
                    self.set_global(g, value);
                } else {
                    self.s[g] = value;
                }
            } else if self.is_watching() {
                self.set_slot(t, slot, value);
            } else {
                *self.tm(t).slot_mut(slot) = value;
            }
            return Ok(());
        }
        self.put_hashed(t, key, value)
    }

    /// A nil or NaN key is an error of the running operation.
    #[inline]
    pub fn check_key(&mut self, key: Value) -> R<()> {
        if key == NIL {
            return Err(self.error("table index is nil"));
        }
        if key.is_num() && key.f().is_nan() {
            return Err(self.error("table index is NaN"));
        }
        Ok(())
    }

    /// `rawset`.
    #[inline]
    pub fn set(&mut self, t: Value, key: Value, value: Value) -> R<()> {
        self.check_key(key)?;
        self.put(t, key, value)
    }

    /// `o[key]`.
    #[inline]
    pub fn index(&mut self, o: Value, key: Value, site: &Site) -> R<Value> {
        if o.is_table() {
            let value = self.get(o, key);
            if value != NIL {
                return Ok(value);
            }
            if self.t(o).meta == 0 {
                self.observe_miss_raw(o, key);
                return Ok(NIL);
            }
        }
        self.index_slow(o, key, site)
    }

    #[cold]
    #[inline(never)]
    pub fn index_slow(&mut self, o: Value, key: Value, site: &Site) -> R<Value> {
        let step = self.index_step(o, key, site)?;
        self.finish(step, site)
    }

    pub fn index_step(&mut self, object: Value, key: Value, site: &Site) -> R<Step> {
        let mut o = object;
        let mut watched = (0u32, 0u64);
        for step in 0..CHAIN {
            if o.is_table() {
                let value = self.get(o, key);
                if value != NIL {
                    return Ok(Step::Value(value));
                }
                if watched.1 == 0 {
                    watched = self.missing_namespace(o);
                }
            }
            let handler = self.metamethod(o, Tm::Index);
            if handler.is_func() {
                return Ok(Step::Call(handler, [o, key, NIL], 2, Tm::Index, watched));
            }
            if handler == NIL {
                if o.is_table() {
                    if watched.1 != 0 {
                        self.observe_miss_direct(watched, key);
                    }
                    return Ok(Step::Value(NIL));
                }
                // The interpreter does not name a table that led here.
                let name = if step == 0 || !object.is_table() {
                    0
                } else {
                    usize::MAX
                };
                return Err(self.fail_on(site, name, "index", o));
            }
            self.pay(1_u64)?;
            o = handler;
        }
        Err(self.fail(site, "loop in gettable"))
    }

    /// A field a table lacks, looked for along `__index` where every table on the way keeps `__index` in one slot and
    /// the field in another. `hops` is the number of `__index` hops already unrolled before calling this helper.
    #[inline(always)]
    pub fn inherited(
        &mut self,
        o: Value,
        index: usize,
        slot: usize,
        hops: usize,
        site: &Site,
    ) -> R<Value> {
        if o == NIL {
            return Ok(NIL);
        }
        let mut t = o.at();
        let remaining = CHAIN.saturating_sub(hops);
        for step in 0..remaining {
            let meta = self.tables[t].meta as usize;
            if meta == 0 {
                return Ok(NIL);
            }
            let next = self.tables[meta].slot(index);
            if next == NIL {
                return Ok(NIL);
            }
            self.pay(1_u64)?;
            if step + 1 == remaining {
                return Err(self.fail(site, "loop in gettable"));
            }
            t = next.at();
            let found = self.tables[t].slot(slot);
            if found != NIL {
                return Ok(found);
            }
        }
        Err(self.fail(site, "loop in gettable"))
    }

    /// The way along `__index` for a field that no table on it has: nil, and a fuel for each step past the first `hops`.
    #[inline]
    pub fn toll(&mut self, mut o: Value, hops: usize, site: &Site) -> R<Value> {
        for _ in hops..CHAIN {
            let next = self.metamethod(o, Tm::Index);
            if next == NIL {
                return Ok(NIL);
            }
            self.pay(1_u64)?;
            o = next;
        }
        Err(self.fail(site, "loop in gettable"))
    }

    /// `o[key] = value`.
    #[inline]
    pub fn set_index(&mut self, o: Value, key: Value, value: Value, site: &Site) -> R<()> {
        if o.is_table() && self.t(o).meta == 0 {
            return self.set(o, key, value).map_err(|e| self.at(e, site));
        }
        self.set_index_slow(o, key, value, site)
    }

    #[cold]
    #[inline(never)]
    pub fn set_index_slow(&mut self, o: Value, key: Value, value: Value, site: &Site) -> R<()> {
        let step = self.set_index_step(o, key, value, site)?;
        self.finish(step, site).map(|_| ())
    }

    pub fn set_index_step(
        &mut self,
        object: Value,
        key: Value,
        value: Value,
        site: &Site,
    ) -> R<Step> {
        let mut o = object;
        for step in 0..CHAIN {
            // Without a metatable it need not be looked for.
            let present = o.is_table() && (self.t(o).meta == 0 || self.get(o, key) != NIL);
            let handler = match present {
                true => NIL,
                false => self.metamethod(o, Tm::NewIndex),
            };
            if handler.is_func() {
                return Ok(Step::Call(
                    handler,
                    [o, key, value],
                    3,
                    Tm::NewIndex,
                    (0, 0),
                ));
            }
            if handler == NIL {
                if o.is_table() {
                    self.storing_at(site);
                    self.set_any(o, key, value).map_err(|e| self.at(e, site))?;
                    return Ok(Step::Value(NIL));
                }
                // The site's second name is for what a table's `__newindex` led to.
                let name = if object.is_table() { step.min(1) } else { 0 };
                return Err(self.fail_on(site, name, "index", o));
            }
            self.pay(1_u64)?;
            o = handler;
        }
        Err(self.fail(site, "loop in settable"))
    }

    // --- arithmetic -----------------------------------------------------------------------------------------

    /// A number, or a string that reads as one (charging canonical coercion fuel `1 + len / 16`).
    pub fn coerce_num(&mut self, v: Value) -> R<Option<f64>> {
        if v.is_num() {
            return Ok(Some(v.f()));
        }
        if !v.is_str() {
            return Ok(None);
        }
        self.pay(luagee_core::fuel::coerce_number(self.str_len(v)))?;
        Ok(num::parse(self.bytes(v, &mut [0; 8])))
    }

    /// A number, or a string that reads as one.
    pub fn coerce(&self, v: Value) -> Option<f64> {
        if v.is_num() {
            return Some(v.f());
        }
        if !v.is_str() {
            return None;
        }
        self.spend(luagee_core::fuel::coerce_number(self.str_len(v)));
        num::parse(self.bytes(v, &mut [0; 8]))
    }

    #[inline(always)]
    pub fn arith(&mut self, op: Op, a: Value, b: Value, site: &Site) -> R<Value> {
        if a.is_num() && b.is_num() {
            return Ok(Value::num(op.apply(self.x.math, a.f(), b.f())));
        }
        self.arith_slow(op, a, b, site)
    }

    #[cold]
    #[inline(never)]
    pub fn arith_slow(&mut self, op: Op, a: Value, b: Value, site: &Site) -> R<Value> {
        let step = self.arith_step(op, a, b, site)?;
        self.finish(step, site)
    }

    pub fn arith_step(&mut self, op: Op, a: Value, b: Value, site: &Site) -> R<Step> {
        let x = self.coerce_num(a)?;
        let y = self.coerce_num(b)?;
        if let (Some(x), Some(y)) = (x, y) {
            return Ok(Step::Value(Value::num(op.apply(self.x.math, x, y))));
        }
        match self.either(a, b, op.event()) {
            NIL => {
                let (i, culprit) = if x.is_some() { (1, b) } else { (0, a) };
                Err(self.fail_on(site, i, "perform arithmetic on", culprit))
            }
            handler => Ok(Step::Call(handler, [a, b, NIL], 2, op.event(), (0, 0))),
        }
    }

    /// The first operand's metamethod, or the second's.
    fn either(&self, a: Value, b: Value, event: Tm) -> Value {
        match self.metamethod(a, event) {
            NIL => self.metamethod(b, event),
            handler => handler,
        }
    }

    /// Arithmetic whose operands can only be numbers or an error (nil, booleans, functions).
    #[cold]
    #[inline(never)]
    pub fn not_number(&mut self, a: Value, b: Value, site: &Site) -> Thrown {
        let (i, culprit) = if a.is_num() { (1, b) } else { (0, a) };
        self.fail_on(site, i, "perform arithmetic on", culprit)
    }

    pub fn unm(&mut self, a: Value, site: &Site) -> R<Value> {
        let step = self.unm_step(a, site)?;
        self.finish(step, site)
    }

    pub fn unm_step(&mut self, a: Value, site: &Site) -> R<Step> {
        if let Some(x) = self.coerce_num(a)? {
            return Ok(Step::Value(Value::num(num::neg(x))));
        }
        match self.metamethod(a, Tm::Unm) {
            NIL => Err(self.fail_on(site, 0, "perform arithmetic on", a)),
            handler => Ok(Step::Call(handler, [a, a, NIL], 2, Tm::Unm, (0, 0))),
        }
    }

    pub fn len(&mut self, a: Value, site: &Site) -> R<Value> {
        if a.is_table() {
            return Ok(Value::int(self.t(a).border()));
        }
        let step = self.len_step(a, site)?;
        self.finish(step, site)
    }

    pub fn len_step(&mut self, a: Value, site: &Site) -> R<Step> {
        if a.is_table() {
            return Ok(Step::Value(Value::int(self.t(a).border())));
        }
        if a.is_str() {
            return Ok(Step::Value(Value::int(self.str_len(a) as i64)));
        }
        match self.metamethod(a, Tm::Len) {
            NIL => Err(self.fail_on(site, 0, "get length of", a)),
            handler => Ok(Step::Call(handler, [a, NIL, NIL], 2, Tm::Len, (0, 0))),
        }
    }

    /// Calls the metamethod an operation came to, if any.
    #[inline]
    pub fn finish(&mut self, step: Step, site: &Site) -> R<Value> {
        match step {
            Step::Value(value) => Ok(value),
            Step::Call(handler, args, n, event, watched) => {
                let prev_top = self.top;
                if event == Tm::Index {
                    if let Err(e) = self.reserve(1) {
                        self.observe_miss_direct(watched, args[1]);
                        return Err(e);
                    }
                    self.stack[prev_top] = args[1];
                    self.top = prev_top + 1;
                }
                let miss = self.capture_observed_miss(watched, args[1]);
                let prev_here = self.handles(event, site);
                let mut scope = FinishScope {
                    vm: self,
                    prev_top,
                    prev_here: Some(prev_here),
                    miss,
                };
                let result = scope.vm.nested_quick(handler, &args[..n]);
                if let Some(prev_here) = scope.prev_here.take() {
                    scope.vm.unhandle(prev_here);
                }
                let result = result.map_err(|e| scope.vm.at(e, &site.of_event(event)));
                if let Some(miss) = scope.miss.take() {
                    let report = !matches!(result, Ok(value) if value != NIL);
                    scope.vm.finish_observed_miss(miss, report);
                }
                result
            }
        }
    }

    // --- comparison -----------------------------------------------------------------------------------------

    #[inline]
    pub fn eq(&mut self, a: Value, b: Value, site: &Site) -> R<bool> {
        let step = self.eq_step(a, b)?;
        Ok(self.finish(step, site)?.truthy())
    }

    pub fn eq_step(&mut self, a: Value, b: Value) -> R<Step> {
        if self.eq_raw(a, b)? {
            return Ok(Step::Value(TRUE));
        }
        let comparable = (a.is_table() && b.is_table()) || (a.is_user() && b.is_user());
        let (mt_a, mt_b) = (self.meta(a), self.meta(b));
        if !comparable || mt_a == 0 || mt_b == 0 {
            return Ok(Step::Value(FALSE));
        }
        let handler = self.metamethod_of(mt_a, Tm::Eq);
        if handler == NIL || (mt_a != mt_b && !handler.same_value(self.metamethod_of(mt_b, Tm::Eq)))
        {
            return Ok(Step::Value(FALSE));
        }
        Ok(Step::Call(handler, [a, b, NIL], 2, Tm::Eq, (0, 0)))
    }

    fn order_handler(&self, a: Value, b: Value, event: Tm) -> Value {
        let handler = self.metamethod(a, event);
        let same = handler != NIL
            && handler.same_value(self.metamethod(b, event))
            && a.type_name() == b.type_name();
        if same { handler } else { NIL }
    }

    #[inline]
    pub fn lt(&mut self, a: Value, b: Value, site: &Site) -> R<bool> {
        let step = self.lt_step(a, b, site)?;
        Ok(self.finish(step, site)?.truthy())
    }

    #[inline]
    pub fn lt_step(&mut self, a: Value, b: Value, site: &Site) -> R<Step> {
        if a.is_num() && b.is_num() {
            return Ok(Step::Value(Value::bool(a.f() < b.f())));
        }
        if a.is_str() && b.is_str() {
            return Ok(Step::Value(Value::bool(
                self.cmp_str(a, b)? == Ordering::Less,
            )));
        }
        match self.order_handler(a, b, Tm::Lt) {
            NIL => Err(self.not_ordered(a, b, site)),
            handler => Ok(Step::Call(handler, [a, b, NIL], 2, Tm::Lt, (0, 0))),
        }
    }

    #[inline]
    pub fn le(&mut self, a: Value, b: Value, site: &Site) -> R<bool> {
        let (step, inverted) = self.le_step(a, b, site)?;
        Ok(self.finish(step, site)?.truthy() != inverted)
    }

    /// `a <= b`; without `__le` it is `not (b < a)`, which the second value says.
    #[inline]
    pub fn le_step(&mut self, a: Value, b: Value, site: &Site) -> R<(Step, bool)> {
        if a.is_num() && b.is_num() {
            return Ok((Step::Value(Value::bool(a.f() <= b.f())), false));
        }
        if a.is_str() && b.is_str() {
            return Ok((
                Step::Value(Value::bool(self.cmp_str(a, b)? != Ordering::Greater)),
                false,
            ));
        }
        let handler = self.order_handler(a, b, Tm::Le);
        if handler != NIL {
            return Ok((Step::Call(handler, [a, b, NIL], 2, Tm::Le, (0, 0)), false));
        }
        match self.order_handler(b, a, Tm::Lt) {
            NIL => Err(self.not_ordered(a, b, site)),
            handler => Ok((Step::Call(handler, [b, a, NIL], 2, Tm::Lt, (0, 0)), true)),
        }
    }

    #[cold]
    pub fn not_ordered(&mut self, a: Value, b: Value, site: &Site) -> Thrown {
        let (x, y) = (a.type_name(), b.type_name());
        let message = if x == y {
            format!("attempt to compare two {x} values")
        } else {
            format!("attempt to compare {x} with {y}")
        };
        self.fail(site, message)
    }

    // --- strings --------------------------------------------------------------------------------------------

    /// `a .. b .. c`, from the right as Lua does; a run of strings and numbers is joined at once.
    #[inline]
    pub fn concat(&mut self, parts: &[Value], site: &Site) -> R<Value> {
        if parts.iter().all(|v| v.is_str() || v.is_num()) {
            return self.join(parts);
        }
        self.concat_slow(parts, site)
    }

    #[cold]
    #[inline(never)]
    fn concat_slow(&mut self, parts: &[Value], site: &Site) -> R<Value> {
        // The operands still to come must outlive a collection in a metamethod.
        let a = self.args(parts)?;
        self.top = a.base + a.n;
        let mut n = a.n;
        let joined = loop {
            match self.concat_step(a.base, &mut n, site) {
                Ok(Step::Value(joined)) => break Ok(joined),
                Ok(step) => match self.finish(step, site) {
                    Ok(value) => self.stack[a.base + n - 1] = value,
                    Err(thrown) => break Err(thrown),
                },
                Err(thrown) => break Err(thrown),
            }
        };
        self.top = a.base;
        joined
    }

    /// Joins the last of the `n` operands at `stack[base..]` as far as strings go; what a metamethod then gives takes
    /// the place of the last one left.
    pub fn concat_step(&mut self, base: usize, n: &mut usize, site: &Site) -> R<Step> {
        let joins = |v: Value| v.is_str() || v.is_num();
        while *n > 1 {
            let parts = &self.stack[base..base + *n];
            let (left, right) = (parts[*n - 2], parts[*n - 1]);
            if joins(left) && joins(right) {
                let start = parts
                    .iter()
                    .rposition(|v| !joins(*v))
                    .map_or(0, |at| at + 1);
                let run = parts[start..].to_vec();
                *n = start + 1;
                self.stack[base + start] = self.join(&run)?;
                continue;
            }
            let handler = self.either(left, right, Tm::Concat);
            if handler == NIL {
                let (operand, culprit) = if joins(left) {
                    (*n - 1, right)
                } else {
                    (*n - 2, left)
                };
                return Err(self.fail_on(site, operand, "concatenate", culprit));
            }
            *n -= 1;
            return Ok(Step::Call(
                handler,
                [left, right, NIL],
                2,
                Tm::Concat,
                (0, 0),
            ));
        }
        Ok(Step::Value(self.stack[base]))
    }

    /// The start, limit or step of a numeric `for`.
    #[inline]
    pub fn for_number(&mut self, v: Value, what: &str, site: &Site) -> R<f64> {
        match self.coerce_num(v)? {
            Some(n) => Ok(n),
            None => Err(self.fail(site, format!("'for' {what} must be a number"))),
        }
    }
}
