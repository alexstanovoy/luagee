//! What a loop calls that holds the items of the tables it indexes in variables of its own.
//!
//! While it does, the tables themselves have none. Two of its tables may be the same one: then the first holds the
//! items and the other nothing, so whatever a variable lacks is looked for here, among everything the loop holds.

use super::error::R;
use super::table::is_queue;
use super::value::{NIL, Value};
use super::{Vm, num};

/// Tables, and the items a loop holds of them.
type Held<'a> = &'a [(Value, &'a [Value])];

impl Vm {
    /// Takes the items out of some tables.
    #[inline]
    pub fn take<const N: usize>(&mut self, tables: [Value; N]) -> [Vec<Value>; N] {
        tables.map(|t| {
            if t.is_table() {
                std::mem::take(&mut self.tm(t).arr)
            } else {
                Vec::new()
            }
        })
    }

    /// Gives them back, the first last: it is the one that has them.
    #[inline]
    pub fn give<const N: usize>(&mut self, held: [(Value, Vec<Value>); N]) {
        for (t, items) in held.into_iter().rev() {
            if t.is_table() {
                self.tm(t).arr = items;
            }
        }
    }

    /// `t[i]`, when it is not among the items at hand.
    #[cold]
    #[inline(never)]
    pub fn missed(&self, t: Value, i: i64, held: Held<'_>) -> Value {
        let Some(table) = self.tables.get(t.at()) else {
            return NIL;
        };
        match items(t, &table.arr, held).get(num::place(i)) {
            Some(value) => *value,
            None => table.get_int_far(i, self.seed),
        }
    }

    /// `#t`, when the items at hand do not end with a value.
    #[cold]
    #[inline(never)]
    pub fn missed_border(&self, t: Value, held: Held<'_>) -> i64 {
        self.tables
            .get(t.at())
            .map_or(0, |table| super::table::border(items(t, &table.arr, held)))
    }

    /// `t[i] = value` among the items held of a table, or after the last while there is room.
    #[inline(always)]
    pub fn hold(&self, items: &mut Vec<Value>, t: Value, i: i64, value: Value) -> bool {
        let at = num::place(i);
        if let Some(slot) = items.get_mut(at) {
            *slot = value;
            return true;
        }
        let is_next = at == items.len() && at < items.capacity();
        let adds = is_next && value != NIL && !is_queue(items) && !self.t(t).is_numbered();
        if adds {
            items.push(value);
        }
        adds
    }

    /// `t[i] = value`, when that is no matter of the items at hand. `own` says which of them are the table's, if that is
    /// sure. They are at hand again after that, also if it failed.
    #[cold]
    #[inline(never)]
    pub fn put_missed<const N: usize>(
        &mut self,
        held: [(Value, Vec<Value>); N],
        own: usize,
        t: Value,
        i: i64,
        value: Value,
    ) -> ([Vec<Value>; N], R<()>) {
        if let Some((_, items)) = held.get(own) {
            let (at, len) = (num::place(i), items.len());
            if at != len && !self.t(t).spans(at, len) {
                // A hash entry: the items stay where they are.
                let done = self.put_hashed(t, Value::int(i), value);
                return (held.map(|(_, items)| items), done);
            }
        }
        let tables = std::array::from_fn(|n| held[n].0);
        self.give(held);
        let done = self.put_int(t, i, value);
        (self.take(tables), done)
    }

    /// Whether [`Vm::poll`] would collect.
    #[inline(always)]
    pub fn is_due(&self) -> bool {
        self.debt > 0
    }
}

/// The items of a table: what a loop holds of it, or else its own.
fn items<'a>(t: Value, own: &'a [Value], held: Held<'a>) -> &'a [Value] {
    held.iter()
        .find(|(h, _)| *h == t)
        .map_or(own, |(_, items)| items)
}
