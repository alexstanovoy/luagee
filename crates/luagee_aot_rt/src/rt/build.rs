//! Tables made from data: a large constructor is one array, read once, instead of code for every field.
//!
//! The array holds a table's items, then its keys each followed by a value. A value is a constant, a table in the same
//! form, or a hole for one the code computed before.

use super::error::R;
use super::table::SLOTS;
use super::value::{NIL, Value};
use super::{PLAIN, Vm};

/// Such parts are values of nil's tag that no Lua value has: what they are is in the bits below it.
const TAG: u64 = 0xfff9 << 48;
const KIND: u32 = 45;
const END: u64 = 1;
const SLOT: u64 = 2;
const HOLE: u64 = 3;
const AT: u64 = 4;
const TABLE: u64 = 5;
/// The bits of the counts of items and of other keys; what is left is the layout's.
const COUNT: u32 = 16;

const fn part(kind: u64, data: u64) -> Value {
    Value(TAG | kind << KIND | data)
}

/// How many layouts there can be, and how many fields a table can have.
pub const LAYOUTS: usize = 1 << (KIND - 2 * COUNT);
pub const FIELDS: usize = 1 << COUNT;

/// A table's start: its layout, its items, and how many hash entries it makes.
pub const fn start(layout: usize, items: usize, keys: usize) -> Value {
    assert!(layout < LAYOUTS);
    assert!(items < FIELDS);
    assert!(keys < FIELDS);
    part(
        TABLE,
        (layout as u64) << (2 * COUNT) | (items as u64) << COUNT | keys as u64,
    )
}

/// Before a table's start: the reserved table it is.
pub const fn at(index: u32) -> Value {
    part(AT, index as u64)
}

pub const fn end() -> Value {
    part(END, 0)
}

/// In place of a key: the slot its value goes to.
pub const fn slot(k: usize) -> Value {
    part(SLOT, k as u64)
}

/// In place of a value: the number of the computed one it is.
pub const fn hole(k: usize) -> Value {
    part(HOLE, k as u64)
}

const fn kind(part: Value) -> (u64, u64) {
    if part.0 >> 48 == TAG >> 48 {
        ((part.0 & !TAG) >> KIND, part.0 & ((1 << KIND) - 1))
    } else {
        (0, 0)
    }
}

impl Vm {
    /// The table some data describes, and those in it; `holes` are the values that are no constants.
    pub fn build(&mut self, data: &'static [Value], holes: &[Value]) -> R<Value> {
        self.read_part(&mut data.iter().copied(), holes)
    }

    fn read_part<I: Iterator<Item = Value>>(&mut self, data: &mut I, holes: &[Value]) -> R<Value> {
        let first = data.next().unwrap_or(NIL);
        let (reserved, start) = match kind(first) {
            (HOLE, k) => return Ok(holes[k as usize]),
            (AT, index) => (
                Some(index as u32),
                data.next().map_or(0, |start| kind(start).1),
            ),
            (TABLE, start) => (None, start),
            _ => return Ok(first),
        };
        let count = |shift: u32| (start >> shift) as usize & ((1 << COUNT) - 1);
        let (layout_id, items, keys) = ((start >> (2 * COUNT)) as u32, count(COUNT), count(0));
        let slots = self.x.program.layouts[layout_id as usize].len();
        let more = slots.saturating_sub(SLOTS);
        let plain = if slots == 0 && layout_id > 0 {
            PLAIN
        } else {
            0
        };
        let layout = layout_id | plain;
        let t = match reserved {
            Some(index) => {
                self.init_table(index as usize, layout, more, &[], keys);
                Value::table(index)
            }
            None => self.make_table(layout, more, &[], keys),
        };
        if items > 0 {
            self.allocated((items * size_of::<Value>()) as isize);
            self.tables[t.at()].arr = Vec::with_capacity(items);
        }
        for i in 1..=items {
            let value = self.read_part(data, holes)?;
            self.put_int(t, i as i64, value)?;
        }
        while let Some(key) = data.next().filter(|key| kind(*key).0 != END) {
            let value = self.read_part(data, holes)?;
            match kind(key) {
                (SLOT, k) => {
                    let k = k as usize;
                    if self.x.program.layouts[layout_id as usize].get(k)
                        == Some(&super::Tm::Mode.name())
                    {
                        self.pay_weak_mode(value)?;
                    }
                    if self.is_watching() {
                        self.set_slot(t, k, value);
                    } else {
                        *self.tables[t.at()].slot_mut(k) = value;
                    }
                }
                _ => self.put(t, key, value)?,
            }
        }
        Ok(t)
    }
}
