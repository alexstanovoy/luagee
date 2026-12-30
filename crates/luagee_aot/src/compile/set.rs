//! Sets of tables and functions, each made once: two are equal when they are the same one, and the union of two that
//! met before is known. In a program whose tables all lead to one another the same large sets are joined all the time.

use std::cell::RefCell;
use std::rc::Rc;

use super::map::HashMap;
use super::ty::{BUILTIN, FUNCTION, Obj};

#[derive(Clone, Debug)]
pub struct Set {
    id: u32,
    /// How many are tables: they come first.
    tables: u32,
    /// Start index of library/host functions (`>= BUILTIN`).
    builtins: u32,
    items: Rc<[Obj]>,
}

#[derive(Default)]
struct Sets {
    count: u32,
    known: HashMap<Rc<[Obj]>, Set>,
    unions: HashMap<(u32, u32), Set>,
    /// The tables of each set alone, and its functions.
    halves: HashMap<u32, [Option<Set>; 2]>,
}

thread_local! {
    static SETS: RefCell<Sets> = RefCell::default();
}

impl PartialEq for Set {
    fn eq(&self, other: &Set) -> bool {
        self.id == other.id
    }
}

impl Set {
    /// Gives up the sets of the last program.
    pub fn forget() {
        SETS.with_borrow_mut(|sets| {
            sets.count = 0;
            sets.known.clear();
            sets.unions.clear();
            sets.halves.clear();
        });
    }

    #[cfg(test)]
    pub fn count() -> u32 {
        SETS.with_borrow(|sets| sets.count)
    }

    /// The set of some objects, unless there are none.
    pub fn of(mut items: Vec<Obj>) -> Option<Set> {
        items.sort_unstable();
        items.dedup();
        (!items.is_empty()).then(|| SETS.with_borrow_mut(|sets| sets.make(items)))
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn items(&self) -> &[Obj] {
        &self.items
    }

    pub fn tables(&self) -> &[Obj] {
        &self.items[..self.tables as usize]
    }

    pub fn functions(&self) -> &[Obj] {
        &self.items[self.tables as usize..]
    }

    /// Library and host functions (`>= BUILTIN`).
    pub fn builtins(&self) -> &[Obj] {
        &self.items[self.builtins as usize..]
    }

    /// The tables among them, and the functions.
    pub fn halves(&self) -> [Option<Set>; 2] {
        if self.tables == 0 || self.tables as usize == self.items.len() {
            let own = Some(self.clone());
            return if self.tables == 0 {
                [None, own]
            } else {
                [own, None]
            };
        }
        SETS.with_borrow_mut(|sets| {
            if let Some(known) = sets.halves.get(&self.id) {
                return known.clone();
            }
            let halves =
                [self.tables(), self.functions()].map(|half| Some(sets.make(half.to_vec())));
            sets.halves.insert(self.id, halves.clone());
            halves
        })
    }

    pub fn union(&self, other: &Set) -> Set {
        if self.id == other.id {
            return self.clone();
        }
        let key = (self.id.min(other.id), self.id.max(other.id));
        SETS.with_borrow_mut(|sets| {
            if let Some(known) = sets.unions.get(&key) {
                return known.clone();
            }
            let (a, b) = (&self.items[..], &other.items[..]);
            let mut items = Vec::with_capacity(a.len() + b.len());
            let (mut i, mut j) = (0, 0);
            while i < a.len() && j < b.len() {
                match a[i].cmp(&b[j]) {
                    std::cmp::Ordering::Less => {
                        items.push(a[i]);
                        i += 1;
                    }
                    std::cmp::Ordering::Greater => {
                        items.push(b[j]);
                        j += 1;
                    }
                    std::cmp::Ordering::Equal => {
                        items.push(a[i]);
                        i += 1;
                        j += 1;
                    }
                }
            }
            items.extend_from_slice(&a[i..]);
            items.extend_from_slice(&b[j..]);
            let made = if items.len() == a.len() {
                self.clone()
            } else if items.len() == b.len() {
                other.clone()
            } else {
                sets.make(items)
            };
            sets.unions.insert(key, made.clone());
            made
        })
    }
}

impl Sets {
    fn make(&mut self, items: Vec<Obj>) -> Set {
        if let Some(known) = self.known.get(&items[..]) {
            return known.clone();
        }
        self.count += 1;
        let set = Set {
            id: self.count,
            tables: items.partition_point(|o| *o < FUNCTION) as u32,
            builtins: items.partition_point(|o| *o < BUILTIN) as u32,
            items: items.into(),
        };
        self.known.insert(set.items.clone(), set.clone());
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_are_numbered_from_the_start_for_every_program() {
        let numbers = || {
            Set::forget();
            let [a, b] = [1, 2].map(|item| Set::of(vec![item, FUNCTION + item]));
            let (a, b) = (a.expect("a set"), b.expect("a set"));
            let all = a.union(&b);
            assert_eq!(all.items(), [1, 2, FUNCTION + 1, FUNCTION + 2]);
            [
                a.id(),
                b.id(),
                all.id(),
                all.halves()[0].as_ref().expect("tables").id(),
            ]
        };
        assert_eq!(numbers(), numbers());
    }
}
